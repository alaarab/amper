//! Local report storage, consent decisions and delivery queues.
use crate::consent::Choice;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Maximum upload size per report in bytes, inclusive at 32 MiB.
pub const LIMIT: u64 = 32 * 1024 * 1024;
#[allow(
    clippy::disallowed_methods,
    reason = "local crash filenames outside simulation"
)]
pub(crate) fn id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn valid(build: &str) -> io::Result<()> {
    if build.len() != 64 || !build.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other("expected executable SHA-256"));
    }
    Ok(())
}

/// Archive the unstripped executable, PDB or individual debug files before distribution.
pub fn archive(
    root: &Path,
    build: &amper_provenance::Provenance,
    file: &Path,
) -> io::Result<PathBuf> {
    valid(&build.sha256)?;
    let dir = root.join(&build.sha256);
    fs::create_dir_all(&dir)?;
    let path = dir.join(file.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let mut input = fs::File::open(file)?;
    let mut output = fs::File::create_new(&path)?;
    io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    Ok(path)
}

pub(crate) fn fingerprint(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Private local directory for crash capture, pending review and approved uploads.
pub struct Inbox {
    pub(crate) root: PathBuf,
    pub(crate) build: String,
}
impl Inbox {
    /// Opens or creates a report directory for an executable identified by its SHA-256 hex
    /// digest.
    ///
    /// # Errors
    /// Fails on invalid digests, directory errors or Unix permissions allowing group or other
    /// access.
    pub fn open(root: &Path, build: &str) -> io::Result<Self> {
        valid(build)?;
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other(
                    "use a private crash directory (chmod 700)",
                ));
            }
        }
        Ok(Self {
            root: root.canonicalize()?,
            build: build.into(),
        })
    }
    /// Call once at startup. Preserve the existing console/debugger hook.
    pub fn install(&self) {
        let root = self.root.clone();
        let build = self.build.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let path = root.join(format!("{build}-{}.panic", id()));
            let offsets = crate::frames::offsets();
            let trace = std::backtrace::Backtrace::force_capture();
            if let Err(err) = write(&path, format!("{info}\n{trace}\n{offsets}").as_bytes()) {
                let _ = writeln!(io::stderr(), "Cannot save panic report: {err}");
            }
            previous(info);
        }));
    }
    /// Sorted paths of unreviewed panic traces and minidumps across builds in this directory.
    ///
    /// # Errors
    /// Propagates directory enumeration and file type errors.
    pub fn pending(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let e = entry?;
            if e.file_type()?.is_file()
                && valid_report(&e.file_name().to_string_lossy())
                && matches!(
                    e.path().extension().and_then(|s| s.to_str()),
                    Some("panic" | "dmp")
                )
            {
                files.push(e.path())
            }
        }
        files.sort();
        Ok(files)
    }
    /// Revoke pending uploads across all past destinations. Serialize with flush.
    pub fn withdraw(&self) -> io::Result<usize> {
        self.purge(false)
    }
    fn purge(&self, events_only: bool) -> io::Result<usize> {
        let mut removed = 0;
        for entry in fs::read_dir(&self.root)? {
            let e = entry?;
            if !e.file_type()?.is_dir() || valid(&e.file_name().to_string_lossy()).is_err() {
                continue;
            }
            for item in fs::read_dir(e.path())? {
                let path = item?.path();
                let ext = path.extension().and_then(|s| s.to_str());
                if ext == Some("event") || (!events_only && matches!(ext, Some("panic" | "dmp"))) {
                    fs::remove_file(path)?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
    /// Defers, deletes or queues one pending report. Sending moves the file to the destination
    /// queue for a later flush.
    ///
    /// # Errors
    /// Rejects unknown paths, sends without a destination or over the size limit, and file
    /// operation failures.
    pub fn decide(
        &self,
        path: &Path,
        choice: Choice,
        destination: Option<&Destination>,
    ) -> io::Result<()> {
        self.reviewed(path, choice, destination, None)
    }
    pub(crate) fn reviewed(
        &self,
        path: &Path,
        choice: Choice,
        destination: Option<&Destination>,
        expected: Option<&str>,
    ) -> io::Result<()> {
        // One folder can have several names: Windows has a short and a long one.
        let same = |found: &PathBuf| {
            found.file_name() == path.file_name()
                && path
                    .parent()
                    .and_then(|dir| dir.canonicalize().ok())
                    .is_some_and(|dir| dir == self.root)
        };
        if !self.pending()?.iter().any(same) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        match choice {
            Choice::Later => Ok(()),
            // The trace first: if it cannot go, the report is still there to ask about.
            Choice::Delete => {
                remove_trace(path)?;
                fs::remove_file(path)
            }
            Choice::Send => {
                if path.metadata()?.len() > LIMIT {
                    return Err(io::Error::other("report exceeds 32 MiB"));
                }
                let dir = destination.ok_or(io::ErrorKind::InvalidInput)?.dir(self);
                fs::create_dir_all(&dir)?;
                let digest = fingerprint(&fs::read(path)?);
                if expected.is_some_and(|value| value != digest) {
                    return Err(io::Error::other("report changed, review again"));
                }
                let name = path.file_name().unwrap().to_string_lossy();
                remove_trace(path)?;
                fs::rename(path, dir.join(format!("{digest}_{name}")))
            }
        }
    }
}
fn remove_trace(path: &Path) -> io::Result<()> {
    if path.extension().is_some_and(|s| s == "dmp" || s == "panic") {
        match fs::remove_file(path.with_extension("trace")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}
fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("partial");
    let mut f = fs::File::create_new(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    drop(f);
    fs::rename(tmp, path)
}

/// Validated report endpoint with a separate on-disk queue for each exact URL.
pub struct Destination(String);
impl Destination {
    /// Validates an HTTPS endpoint, also permitting HTTP on `127.0.0.1`.
    ///
    /// # Errors
    /// Rejects malformed URIs, missing hosts, embedded credentials and unsupported schemes.
    pub fn new(url: &str) -> io::Result<Self> {
        let uri = url.parse::<ureq::http::Uri>().map_err(io::Error::other)?;
        if uri.host().is_none_or(str::is_empty)
            || uri.authority().is_some_and(|a| a.as_str().contains('@'))
            || !(uri.scheme_str() == Some("https")
                || (uri.scheme_str() == Some("http") && uri.host() == Some("127.0.0.1")))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(url.into()))
    }
    /// Original endpoint string used for consent display and queue selection.
    pub fn url(&self) -> &str {
        &self.0
    }
    fn dir(&self, inbox: &Inbox) -> PathBuf {
        inbox.root.join(
            Sha256::digest(self.0.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
    }
    /// Pass the current player preference on every call. Revocation purges queued events.
    pub fn telemetry(&self, inbox: &Inbox, opt_in: bool, event: Option<&str>) -> io::Result<()> {
        let dir = self.dir(inbox);
        fs::create_dir_all(&dir)?;
        if !opt_in {
            inbox.purge(true)?;
        } else if let Some(name) = event {
            if name.is_empty()
                || name.len() > 80
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            write(
                &dir.join(format!("{}-{}.event", inbox.build, id())),
                name.as_bytes(),
            )?;
        }
        Ok(())
    }
    /// Run on a single background worker. Failed deliveries remain on disk.
    pub fn flush(&self, inbox: &Inbox, opt_in: bool) -> io::Result<usize> {
        self.telemetry(inbox, opt_in, None)?;
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(15)))
            .build()
            .into();
        let mut sent = 0;
        let mut rejected = false;
        for entry in fs::read_dir(self.dir(inbox))? {
            let e = entry?;
            let path = e.path();
            if !e.file_type()?.is_file()
                || !matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("panic" | "dmp" | "event")
                )
            {
                continue;
            }
            if !opt_in && path.extension().is_some_and(|ext| ext == "event") {
                continue;
            }
            if e.metadata()?.len() > LIMIT {
                continue;
            }
            let file_name = e.file_name();
            let name = file_name.to_str().ok_or(io::ErrorKind::InvalidData)?;
            let bytes = fs::read(&path)?;
            let name = if path.extension().is_some_and(|ext| ext == "event") {
                name
            } else {
                let Some((digest, original)) = name.split_once('_') else {
                    continue;
                };
                if fingerprint(&bytes) != digest {
                    rejected = true;
                    continue;
                }
                original
            };
            if !valid_report(name) {
                continue;
            }
            let response = agent
                .post(&self.0)
                .header("X-Amper-Report", name)
                .send(bytes.as_slice())
                .map_err(io::Error::other)?;
            if !response.status().is_success() {
                if response.status().is_client_error()
                    && !matches!(response.status().as_u16(), 408 | 429)
                {
                    if path.extension().is_none_or(|s| s != "event") {
                        fs::rename(&path, inbox.root.join(name))?;
                    }
                    rejected = true;
                    continue;
                }
                return Err(io::Error::other("delivery failed, retry later"));
            }
            fs::remove_file(path)?;
            sent += 1;
        }
        if rejected {
            return Err(io::Error::other("delivery rejected, review reports"));
        }
        Ok(sent)
    }
}

/// Checks the filename for a 64-digit hex build hash, a 1–95 character ID of digits and hyphens,
/// and a panic, event, dmp or trace suffix.
pub fn valid_report(name: &str) -> bool {
    let Some((stem, kind)) = name.rsplit_once('.') else {
        return false;
    };
    let Some((hash, id)) = stem.split_once('-') else {
        return false;
    };
    matches!(kind, "panic" | "event" | "dmp" | "trace")
        && hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && !id.is_empty()
        && id.len() < 96
        && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

#[test]
fn rejects_empty_destination_host() {
    assert!(Destination::new("https://:443").is_err());
}
