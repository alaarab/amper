//! Finding and running headless Blender, and the Python it runs.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use serde::Serialize;

use super::{Result, Unit};

/// The scripts in `blender/`, compiled in so the tool and the scripts it runs always match.
const SCRIPTS: [(&str, &str); 5] = [
    ("amper_art.py", include_str!("blender/amper_art.py")),
    ("run_build.py", include_str!("blender/run_build.py")),
    ("export_unit.py", include_str!("blender/export_unit.py")),
    ("bake.py", include_str!("blender/bake.py")),
    ("render_review.py", include_str!("blender/render_review.py")),
];

/// WSL starts the Windows program through a socket that sometimes times out under load.
const LAUNCH_ATTEMPTS: u64 = 5;

pub(super) fn scripts_hash() -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for (name, script) in SCRIPTS {
        hash.update(name);
        hash.update(script);
    }
    super::provenance::hex(&hash.finalize())
}

/// Located Blender executable with host path translation for Windows builds launched from WSL.
pub struct Blender {
    pub(super) exe: PathBuf,
    /// The Windows build started from WSL: paths it is given must be Windows paths.
    windows_from_wsl: bool,
}

impl Blender {
    /// `AMPER_BLENDER`, then `blender` on the PATH, then the usual install folders.
    pub fn find() -> Result<Self> {
        let exe = match std::env::var_os("AMPER_BLENDER") {
            Some(path) => {
                let path = PathBuf::from(path);
                if !path.is_file() {
                    return Err(format!(
                        "AMPER_BLENDER names {}, which is not a file",
                        path.display()
                    ));
                }
                path
            }
            None => search().ok_or(
                "Blender not found: set AMPER_BLENDER to the Blender executable \
                 (on WSL, the Windows blender.exe works)",
            )?,
        };
        let windows_from_wsl = cfg!(target_os = "linux")
            && exe
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
        Ok(Self {
            exe,
            windows_from_wsl,
        })
    }

    /// A path as this Blender reads it.
    pub fn path(&self, path: &Path) -> Result<String> {
        if !self.windows_from_wsl {
            return Ok(path.display().to_string());
        }
        let output = Command::new("wslpath")
            .arg("-w")
            .arg(path)
            .output()
            .map_err(|error| format!("wslpath: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "wslpath -w {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// Runs `script` (one of [`SCRIPTS`]) with `job` written as its job file, on `blend` when
    /// given. The output goes to `<work>/<step>.log`; the step fails unless the script printed
    /// its `AMPER_ART_DONE` line.
    pub fn run_script(
        &self,
        unit: &Unit,
        step: &str,
        blend: Option<&Path>,
        script: &str,
        job: &impl Serialize,
        summary: &mut super::Summary,
    ) -> Result<String> {
        let work = unit.work_dir();
        let scripts = write_scripts(&work)?;
        let job_path = work.join(format!("{step}.job.json"));
        write_json(&job_path, job)?;
        let mut args = vec!["-b".to_owned(), "--factory-startup".to_owned()];
        if let Some(blend) = blend {
            args.push(self.path(blend)?);
        }
        args.extend([
            "--python-exit-code".into(),
            "1".into(),
            "-P".into(),
            self.path(&scripts.join(script))?,
            "--".into(),
            "--job".into(),
            self.path(&job_path)?,
        ]);
        let log = work.join(format!("{step}.log"));
        let (_, output) = self.launch(&args, summary)?;
        fs::write(&log, &output).map_err(|error| format!("{}: {error}", log.display()))?;
        let done = format!("AMPER_ART_DONE {step}");
        if let Some(line) = output.lines().find(|line| line.starts_with(&done)) {
            return Ok(line["AMPER_ART_DONE ".len()..].to_owned());
        }
        Err(failure(&output, &log))
    }

    /// Runs a unit's own script on `blend` with `args` after `--`. The step fails unless
    /// Blender exits cleanly.
    pub fn run_own_script(
        &self,
        unit: &Unit,
        step: &str,
        blend: &Path,
        script: &Path,
        script_args: &[String],
        summary: &mut super::Summary,
    ) -> Result<()> {
        let mut args = vec![
            "-b".to_owned(),
            "--factory-startup".to_owned(),
            self.path(blend)?,
            "--python-exit-code".into(),
            "1".into(),
            "-P".into(),
            self.path(script)?,
            "--".into(),
        ];
        args.extend_from_slice(script_args);
        let work = unit.work_dir();
        fs::create_dir_all(&work).map_err(|error| format!("{}: {error}", work.display()))?;
        let log = work.join(format!("{step}.log"));
        let (success, output) = self.launch(&args, summary)?;
        fs::write(&log, &output).map_err(|error| format!("{}: {error}", log.display()))?;
        if success {
            Ok(())
        } else {
            Err(failure(&output, &log))
        }
    }

    /// Runs Blender with `args` once the load is under the limit and the next Blender slot
    /// is free, waiting out WSL's failures to start it. Returns whether it exited cleanly, and
    /// everything it printed.
    fn launch(&self, args: &[String], summary: &mut super::Summary) -> Result<(bool, String)> {
        // Read the settings first, so a bad one fails before any waiting.
        let count = slots_from_env()?;
        let wait = LoadWait::from_env()?;
        let quiet = summary.quiet;
        let report = |line: String| {
            if !quiet {
                eprintln!("{line}");
            }
        };
        // The load first, so the slot is held only while Blender runs.
        wait.wait(load_average, |duration| summary.pause(duration), report)?;
        let _slot = Slot::acquire(
            &Slot::shared_path(),
            &Slot::user_path(),
            count,
            wait.max_wait,
            |duration| summary.pause(duration),
            report,
        )?;
        for attempt in 1..=LAUNCH_ATTEMPTS {
            let output = niced(&self.exe)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .map_err(|error| format!("could not start {}: {error}", self.exe.display()))?;
            let mut text = String::from_utf8_lossy(&output.stdout).replace('\r', "");
            text.push_str(&String::from_utf8_lossy(&output.stderr).replace('\r', ""));
            if !wsl_launch_failed(&text) {
                return Ok((output.status.success(), text));
            }
            eprintln!("blender: WSL could not start Blender (attempt {attempt}), retrying");
            if attempt < LAUNCH_ATTEMPTS {
                std::thread::sleep(Duration::from_secs(attempt * 5));
            }
        }
        Err(format!(
            "WSL could not start {} after {LAUNCH_ATTEMPTS} attempts",
            self.exe.display()
        ))
    }
}

pub(super) fn slots_from_env() -> Result<usize> {
    let value = std::env::var_os("AMPER_ART_SLOTS");
    slot_count(
        value.as_ref().map(|v| v.to_str().unwrap_or("")),
        host_threads(),
    )
}

fn slot_count(value: Option<&str>, threads: usize) -> Result<usize> {
    let Some(text) = value else {
        return Ok((threads / 8).clamp(1, 4));
    };
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=16).contains(n))
        .ok_or_else(|| format!("AMPER_ART_SLOTS is {text:?}; expected a whole number from 1 to 16"))
}

fn numbered(base: &Path, index: usize) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    if index > 1 {
        name.push(format!(".{index}"));
    }
    name.into()
}

pub(super) fn status() -> Result<String> {
    slot_status(
        &Slot::shared_path(),
        &Slot::user_path(),
        slots_from_env()?,
        load_average(),
        LoadWait::from_env()?.limit,
    )
}

fn slot_status(
    shared: &Path,
    own: &Path,
    count: usize,
    load: Option<f32>,
    limit: f32,
) -> Result<String> {
    let load = load.map_or_else(|| "unavailable".to_owned(), |n| n.to_string());
    let mut lines = vec![format!("1-minute load: {load} (limit {limit})")];
    for index in 1..=count {
        let mut path = numbered(shared, index);
        let opened = match fs::File::open(&path) {
            Err(error)
                if error.kind() != std::io::ErrorKind::NotFound
                    || !path
                        .parent()
                        .is_some_and(|dir| dir.as_os_str().is_empty() || dir.is_dir()) =>
            {
                path = numbered(own, index);
                fs::File::open(&path)
            }
            result => result,
        };
        let free = match opened {
            Ok(file) => Slot::try_lock(&file, &path)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let state = if free { "free" } else { "held" };
        lines.push(format!("slot {index}: {state} ({})", path.display()));
    }
    Ok(lines.join("\n"))
}

/// Dropping the file releases this run's slot.
struct Slot {
    _file: fs::File,
}

impl Slot {
    fn folder() -> PathBuf {
        // Not `temp_dir()` on Unix: TMPDIR can differ between shells on one machine.
        if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        }
    }

    /// The machine's lock file, or `AMPER_ART_LOCK`: another file, for the tool's own tests,
    /// so a test run never waits on a real one.
    fn shared_path() -> PathBuf {
        std::env::var_os("AMPER_ART_LOCK").map_or_else(
            || Self::folder().join("amper-art-blender.lock"),
            PathBuf::from,
        )
    }

    /// The fallback when the shared lock file cannot be opened: one per user.
    fn user_path() -> PathBuf {
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_default();
        Self::folder().join(user_lock_name(process_uid(), &user))
    }

    /// Open each file once, on first use. A blocked lock stays in the pool for each retry.
    fn acquire(
        shared: &Path,
        own: &Path,
        count: usize,
        max_wait: Duration,
        mut pause: impl FnMut(Duration),
        mut say: impl FnMut(String),
    ) -> Result<Self> {
        let mut locks = Vec::with_capacity(count);
        let mut waited = Duration::ZERO;
        let mut reported = None;
        loop {
            for index in 1..=count {
                if locks.len() < index {
                    let path = numbered(shared, index);
                    let pair = match Self::open(&path) {
                        Ok(file) => (file, path),
                        Err(error) => {
                            let fallback = numbered(own, index);
                            say(format!(
                                "blender: cannot open the shared lock {} ({error}); using {}, so this slot is only shared by this user",
                                path.display(),
                                fallback.display()
                            ));
                            let file = Self::open(&fallback)
                                .map_err(|error| format!("{}: {error}", fallback.display()))?;
                            (file, fallback)
                        }
                    };
                    locks.push(pair);
                }
                let (file, path) = &locks[index - 1];
                if Self::try_lock(file, path)? {
                    if reported.is_some() || count > 1 {
                        say(format!("blender: took slot {index} ({})", path.display()));
                    }
                    return Ok(Self {
                        _file: locks.swap_remove(index - 1).0,
                    });
                }
            }
            let held = || {
                locks
                    .iter()
                    .map(|(_, path)| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if waited >= max_wait {
                return Err(format!(
                    "{} {} after {}. Stop any hung Blender by hand, then run again (AMPER_ART_MAX_WAIT sets how long a run waits)",
                    if count == 1 {
                        "another amper art Blender run still holds"
                    } else {
                        "other amper art Blender runs still hold"
                    },
                    held(),
                    span(waited)
                ));
            }
            if reported.is_none_or(|at| waited - at >= REPORT_EVERY) {
                say(format!(
                    "blender: waiting for a slot (held: {}): {} of at most {}",
                    held(),
                    span(waited),
                    span(max_wait)
                ));
                reported = Some(waited);
            }
            let delay = LOCK_POLL.min(max_wait - waited);
            pause(delay);
            waited += delay;
        }
    }

    fn try_lock(file: &fs::File, path: &Path) -> Result<bool> {
        match file.try_lock() {
            Ok(()) => Ok(true),
            Err(fs::TryLockError::WouldBlock) => Ok(false),
            Err(fs::TryLockError::Error(error)) => Err(format!("{}: {error}", path.display())),
        }
    }

    /// The slot at `path`, or `None` while another run holds it.
    #[cfg(test)]
    fn try_acquire(path: &Path) -> Result<Option<Self>> {
        let file = Self::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self::try_lock(&file, path)?.then_some(Self { _file: file }))
    }

    /// Opens the lock file read-only when it exists: another user's file is read-only to this
    /// one, and a lock works on a read-only descriptor. A missing one is created, readable and
    /// writable by every user.
    fn open(path: &Path) -> std::io::Result<fs::File> {
        match fs::File::open(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            opened => return opened,
        }
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    // The umask narrows the mode a file is created with.
                    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
                }
                Ok(file)
            }
            // Another run created it first.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => fs::File::open(path),
            Err(error) => Err(error),
        }
    }
}

/// The uid this process runs as: the owner of `/proc/self`, where there is one.
#[cfg(unix)]
fn process_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").ok().map(|meta| meta.uid())
}

#[cfg(not(unix))]
fn process_uid() -> Option<u32> {
    None
}

/// This user's lock file name: by uid where known (cron, services and containers often have
/// no `USER`), else by the user name with every character outside `[A-Za-z0-9_-]` replaced,
/// so it is always one plain file name.
fn user_lock_name(uid: Option<u32>, user: &str) -> String {
    let id = match uid {
        Some(uid) => format!("uid{uid}"),
        None => {
            let clean: String = user
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if clean.is_empty() {
                "user".into()
            } else {
                clean
            }
        }
    };
    format!("amper-art-blender-{id}.lock")
}

/// A wait's length for a message: `45 s`, `1 minute`, `30 minutes` or `2 min 30 s`.
fn span(time: Duration) -> String {
    match (time.as_secs() / 60, time.as_secs() % 60) {
        (0, seconds) => format!("{seconds} s"),
        (1, 0) => "1 minute".into(),
        (minutes, 0) => format!("{minutes} minutes"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    }
}

/// How often the slot and the load are polled while waiting, and how often a wait is reported.
const LOCK_POLL: Duration = Duration::from_secs(2);
const LOAD_POLL: Duration = Duration::from_secs(15);
const REPORT_EVERY: Duration = Duration::from_secs(60);

/// The wait for the machine's load before Blender starts: while the 1-minute load average
/// (where `/proc/loadavg` reports it) is at or over `limit`, for at most `max_wait`.
#[derive(Debug, PartialEq)]
struct LoadWait {
    limit: f32,
    max_wait: Duration,
}

impl LoadWait {
    /// `AMPER_ART_MAX_LOAD` (default: 1.5 times the host's CPU threads) and `AMPER_ART_MAX_WAIT`
    /// (seconds; default 30 minutes).
    fn from_env() -> Result<Self> {
        Self::parse(
            std::env::var("AMPER_ART_MAX_LOAD").ok().as_deref(),
            std::env::var("AMPER_ART_MAX_WAIT").ok().as_deref(),
            host_threads(),
        )
    }

    fn parse(limit: Option<&str>, max_wait: Option<&str>, threads: usize) -> Result<Self> {
        let limit = match limit {
            Some(text) => text
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|limit| limit.is_finite() && *limit > 0.0)
                .ok_or_else(|| {
                    format!("AMPER_ART_MAX_LOAD is {text:?}; expected a number above 0")
                })?,
            None => 1.5 * threads.max(1) as f32,
        };
        let max_wait =
            match max_wait {
                Some(text) => Duration::from_secs(text.trim().parse::<u64>().map_err(|_| {
                    format!("AMPER_ART_MAX_WAIT is {text:?}; expected whole seconds")
                })?),
                None => Duration::from_secs(30 * 60),
            };
        Ok(Self { limit, max_wait })
    }

    /// Waits while `load` reads at or over the limit, pausing with `pause` and reporting
    /// through `say` when the wait starts and once a minute after; gives up after `max_wait`.
    fn wait(
        &self,
        mut load: impl FnMut() -> Option<f32>,
        mut pause: impl FnMut(Duration),
        mut say: impl FnMut(String),
    ) -> Result<()> {
        let mut waited = Duration::ZERO;
        let mut reported = None;
        while let Some(now) = load().filter(|now| *now >= self.limit) {
            if waited >= self.max_wait {
                return Err(format!(
                    "the 1-minute load stayed at or over {} for {} (it is {now:.1}); \
                     run again later, or raise AMPER_ART_MAX_LOAD or AMPER_ART_MAX_WAIT",
                    self.limit,
                    span(waited)
                ));
            }
            if reported.is_none_or(|at| waited - at >= REPORT_EVERY) {
                say(format!(
                    "blender: waiting for the 1-minute load ({now:.1}) to drop under {}: {} of \
                     at most {} (AMPER_ART_MAX_LOAD and AMPER_ART_MAX_WAIT set these)",
                    self.limit,
                    span(waited),
                    span(self.max_wait)
                ));
                reported = Some(waited);
            }
            pause(LOAD_POLL);
            waited += LOAD_POLL;
        }
        Ok(())
    }
}

/// The 1-minute load average, where the system reports one (`/proc/loadavg`).
fn load_average() -> Option<f32> {
    one_minute_load(&fs::read_to_string("/proc/loadavg").ok()?)
}

/// The first field of `/proc/loadavg`.
fn one_minute_load(loadavg: &str) -> Option<f32> {
    loadavg.split_whitespace().next()?.parse().ok()
}

/// CPU threads on the host. The load average counts the whole host, while
/// `available_parallelism` follows a container's CPU quota, so `/proc/cpuinfo` comes first.
fn host_threads() -> usize {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .map(|text| cpuinfo_threads(&text))
        .filter(|threads| *threads > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |threads| threads.get()))
}

fn cpuinfo_threads(cpuinfo: &str) -> usize {
    cpuinfo
        .lines()
        .filter(|line| {
            line.split(':')
                .next()
                .is_some_and(|key| key.trim() == "processor")
        })
        .count()
}

/// Blender at a lower priority where `nice` exists, so a render leaves the machine usable.
fn niced(exe: &Path) -> Command {
    if cfg!(unix)
        && Command::new("nice")
            .arg("true")
            .status()
            .is_ok_and(|s| s.success())
    {
        let mut command = Command::new("nice");
        command.args(["-n", "10"]).arg(exe);
        command
    } else {
        Command::new(exe)
    }
}

/// WSL prints this instead of starting the program; nothing has run, so it is safe to retry.
fn wsl_launch_failed(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.contains("UtilAcceptVsock") && line.contains("accept4 failed"))
        && !output.lines().any(|line| {
            line.strip_prefix("Blender ")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
}

/// The script's own error lines when it printed any, otherwise the end of the log.
fn failure(output: &str, log: &Path) -> String {
    let errors: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix("AMPER_ART_ERROR "))
        .collect();
    if !errors.is_empty() {
        return errors.join("\n");
    }
    let lines: Vec<_> = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    format!(
        "Blender failed. Last lines of {}:\n{}",
        log.display(),
        lines[lines.len().saturating_sub(25)..].join("\n")
    )
}

/// Writes the scripts into `<work>/blender/`, or uses `AMPER_ART_PYTHON` (a folder holding
/// edited copies) to try script changes without rebuilding the tool.
fn write_scripts(work: &Path) -> Result<PathBuf> {
    if let Some(folder) = std::env::var_os("AMPER_ART_PYTHON") {
        let folder = PathBuf::from(folder);
        eprintln!(
            "blender: running the scripts in {} (AMPER_ART_PYTHON), not the ones built into amper",
            folder.display()
        );
        return Ok(folder);
    }
    let folder = work.join("blender");
    fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    for (name, text) in SCRIPTS {
        let path = folder.join(name);
        fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(folder)
}

/// Create parent directories and write pretty JSON with a final newline.
///
/// # Errors
///
/// Reports serialization, directory creation and file write failures.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let mut text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    text.push('\n');
    fs::write(path, text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Decode the complete JSON file into the requested type.
///
/// # Errors
///
/// Reports read and deserialization failures with the source path.
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

fn search() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .flat_map(|dir| ["blender", "blender.exe"].map(|name| dir.join(name)))
            .find(|path| path.is_file())
    });
    on_path.or_else(|| {
        let mut found: Vec<PathBuf> = install_folders()
            .into_iter()
            .flat_map(|(folder, prefix, exe)| {
                fs::read_dir(&folder)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(move |entry| {
                        entry
                            .file_name()
                            .to_string_lossy()
                            .to_lowercase()
                            .starts_with(prefix)
                    })
                    .map(move |entry| entry.path().join(exe))
            })
            .filter(|path| path.is_file())
            .collect();
        // The newest version sorts last.
        found.sort();
        found.pop()
    })
}

/// Folders holding versioned Blender installs: (folder, entry prefix, executable inside).
fn install_folders() -> Vec<(PathBuf, &'static str, &'static str)> {
    let mut folders = Vec::new();
    if cfg!(target_os = "macos") {
        folders.push(("/Applications".into(), "blender", "Contents/MacOS/Blender"));
    } else if cfg!(windows) {
        folders.push((
            r"C:\Program Files\Blender Foundation".into(),
            "blender",
            "blender.exe",
        ));
    } else {
        folders.push(("/opt".into(), "blender", "blender"));
        // WSL: the Windows installs on each drive, from the installer or unpacked by hand.
        for drive in fs::read_dir("/mnt").into_iter().flatten().flatten() {
            let drive = drive.path();
            folders.push((
                drive.join("Program Files/Blender Foundation"),
                "blender",
                "blender.exe",
            ));
            folders.push((drive.join("Tools"), "blender", "blender.exe"));
        }
    }
    folders
}

impl std::fmt::Debug for Blender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Blender({})", self.exe.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slot_defaults_follow_host_threads() {
        for (threads, count) in [(4, 1), (8, 1), (20, 2), (64, 4)] {
            assert_eq!(slot_count(None, threads).unwrap(), count);
        }
        for count in 1..=16 {
            assert_eq!(slot_count(Some(&count.to_string()), 20).unwrap(), count);
        }
    }

    #[test]
    fn invalid_slot_counts_are_refused() {
        for bad in ["", "0", "17", "-1", "1.5", "many"] {
            assert!(
                slot_count(Some(bad), 20)
                    .unwrap_err()
                    .contains("AMPER_ART_SLOTS")
            );
        }
    }

    #[test]
    fn two_runs_hold_slots_and_a_third_takes_the_first_released() {
        let folder = test_folder("two");
        let path = folder.join("custom.lock");
        let own = folder.join("own.lock");
        let take = || Slot::acquire(&path, &own, 2, Duration::ZERO, |_| panic!(), |_| {});
        let _first = take().unwrap();
        let mut second = Some(take().unwrap());
        let error = take().err().unwrap();
        assert!(error.contains("custom.lock") && error.contains("custom.lock.2"));
        let mut said = Vec::new();
        let _third = Slot::acquire(
            &path,
            &own,
            2,
            LOCK_POLL,
            |_| drop(second.take()),
            |s| said.push(s),
        )
        .unwrap();
        assert!(said[0].contains("custom.lock.2"));
        assert!(said[1].contains("slot 2"));
        assert!(
            Slot::try_acquire(&folder.join("custom.lock.2"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn numbered_slots_use_the_user_fallback() {
        let folder = test_folder("fallback-two");
        let own = folder.join("own.lock");
        let _first = Slot::try_acquire(&own).unwrap();
        let _second = Slot::acquire(
            &folder.join("missing/shared"),
            &own,
            2,
            Duration::ZERO,
            |_| panic!(),
            |_| {},
        )
        .unwrap();
        assert!(
            Slot::try_acquire(&folder.join("own.lock.2"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn status_reports_free_and_held_without_creating_or_retaining_locks() {
        let folder = test_folder("status");
        let path = folder.join("custom");
        let second = folder.join("custom.2");
        let _held = Slot::try_acquire(&path).unwrap();
        let report = slot_status(&path, &folder.join("own"), 3, Some(29.5), 30.0).unwrap();
        assert!(report.contains("slot 1: held") && report.contains("slot 2: free"));
        assert!(report.contains("29.5") && report.contains("limit 30"));
        assert!(!second.exists());
        drop(Slot::try_acquire(&second).unwrap());
        slot_status(&path, &folder.join("own"), 3, None, 30.0).unwrap();
        assert!(Slot::try_acquire(&second).unwrap().is_some());
    }

    #[test]
    fn status_uses_a_relative_lock_name_before_creation() {
        let path = format!("relative-{}.lock", std::process::id());
        let report = slot_status(Path::new(&path), Path::new("own.lock"), 1, None, 30.0).unwrap();
        assert!(report.contains(&path), "{report}");
    }

    #[test]
    fn status_needs_no_unit() {
        super::super::execute(&["status".into()], &mut super::super::Summary::default()).unwrap();
    }

    #[test]
    fn a_second_blender_run_waits_for_the_first() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("slot-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("blender.lock");
        let first = Slot::try_acquire(&path)
            .unwrap()
            .expect("nothing holds the slot yet");
        assert!(
            Slot::try_acquire(&path).unwrap().is_none(),
            "two runs held the slot at once"
        );
        drop(first);
        assert!(
            Slot::try_acquire(&path).unwrap().is_some(),
            "the slot stayed held"
        );
    }

    /// Another user's lock file is read-only to this one; it must still serve as the lock.
    #[cfg(unix)]
    #[test]
    fn a_lock_file_this_user_cannot_write_is_still_locked() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("read-only-slot-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("blender.lock");
        fs::write(&path, "").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        let first = Slot::try_acquire(&path)
            .unwrap()
            .expect("nothing holds the slot yet");
        assert!(Slot::try_acquire(&path).unwrap().is_none());
        drop(first);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }

    /// A shared lock file that cannot be opened: one line says so, and this user's lock is
    /// used instead.
    #[test]
    fn an_unusable_shared_lock_falls_back_to_this_users_lock() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("fallback-slot-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let shared = folder.join("missing-folder/blender.lock");
        let own = folder.join("own.lock");
        let mut said = Vec::new();
        let slot = Slot::acquire(
            &shared,
            &own,
            1,
            Duration::ZERO,
            |_| panic!("waited"),
            |line| said.push(line),
        )
        .unwrap();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("cannot open the shared lock"), "{said:?}");
        assert!(
            Slot::try_acquire(&own).unwrap().is_none(),
            "the user's lock is not held"
        );
        drop(slot);
    }

    /// A run whose Blender hangs holds the slot: the next one says so each minute and gives
    /// up after the bound, naming the lock file.
    #[test]
    fn a_held_slot_is_waited_for_at_most_the_bound() {
        let folder = test_folder("held-slot");
        let path = folder.join("blender.lock");
        let _held = Slot::try_acquire(&path)
            .unwrap()
            .expect("nothing holds the slot yet");
        let mut paused = Duration::ZERO;
        let mut said = Vec::new();
        let error = Slot::acquire(
            &path,
            &folder.join("own.lock"),
            1,
            Duration::from_secs(150),
            |time| paused += time,
            |line| said.push(line),
        )
        .err()
        .expect("took a held slot");
        assert_eq!(paused, Duration::from_secs(150));
        assert_eq!(said.len(), 3, "{said:#?}");
        assert!(
            said[0].contains(": 0 s of at most 2 min 30 s"),
            "{}",
            said[0]
        );
        assert!(
            said[2].contains(": 2 minutes of at most 2 min 30 s"),
            "{}",
            said[2]
        );
        assert!(
            error.contains("another amper art Blender run still holds")
                && error.contains(&path.display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn the_slot_is_taken_once_the_other_run_lets_go() {
        let folder = test_folder("released-slot");
        let path = folder.join("blender.lock");
        let mut held = Slot::try_acquire(&path).unwrap();
        let mut pauses = 0;
        let slot = Slot::acquire(
            &path,
            &folder.join("own.lock"),
            1,
            Duration::from_secs(60),
            |_| {
                pauses += 1;
                drop(held.take());
            },
            |_| {},
        );
        assert!(slot.is_ok());
        assert_eq!(pauses, 1);
    }

    #[test]
    fn the_users_own_lock_is_one_plain_file_name() {
        assert_eq!(
            user_lock_name(Some(1000), "x"),
            "amper-art-blender-uid1000.lock"
        );
        assert_eq!(
            user_lock_name(None, "a/b c.d\\e"),
            "amper-art-blender-a_b_c_d_e.lock"
        );
        assert_eq!(user_lock_name(None, ".."), "amper-art-blender-__.lock");
        assert_eq!(user_lock_name(None, ""), "amper-art-blender-user.lock");
        if cfg!(target_os = "linux") {
            assert!(process_uid().is_some());
        }
    }

    fn test_folder(name: &str) -> PathBuf {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/amper-art-test")
            .join(format!("{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_load_limit_is_a_number_above_zero() {
        for bad in ["0", "-3", "NaN", "inf", "lots", ""] {
            let error = LoadWait::parse(Some(bad), None, 8).unwrap_err();
            assert!(error.contains("AMPER_ART_MAX_LOAD"), "{bad}: {error}");
        }
        assert_eq!(LoadWait::parse(Some("12.5"), None, 8).unwrap().limit, 12.5);
        let default = LoadWait::parse(None, None, 8).unwrap();
        assert_eq!(
            default,
            LoadWait {
                limit: 12.0,
                max_wait: Duration::from_secs(1800)
            }
        );
        assert_eq!(
            LoadWait::parse(None, Some("90"), 8).unwrap().max_wait,
            Duration::from_secs(90)
        );
        assert!(LoadWait::parse(None, Some("soon"), 8).is_err());
    }

    /// Under a load that never drops: a line each minute, then an error after the bound.
    #[test]
    fn the_load_wait_reports_each_minute_and_gives_up() {
        let wait = LoadWait {
            limit: 10.0,
            max_wait: Duration::from_secs(30 * 60),
        };
        let mut paused = Duration::ZERO;
        let mut said = Vec::new();
        let error = wait
            .wait(|| Some(12.0), |time| paused += time, |line| said.push(line))
            .unwrap_err();
        assert_eq!(paused, Duration::from_secs(30 * 60));
        assert_eq!(said.len(), 30, "{said:#?}");
        assert!(said[0].contains("load (12.0) to drop under 10: 0 s of at most 30 minutes"));
        assert!(
            said[29].contains(": 29 minutes of at most 30 minutes"),
            "{}",
            said[29]
        );
        assert!(error.contains("for 30 minutes"), "{error}");
    }

    #[test]
    fn the_load_wait_ends_when_the_load_drops() {
        let wait = LoadWait {
            limit: 10.0,
            max_wait: Duration::from_secs(60),
        };
        let mut loads = [12.0, 10.0, 9.5].into_iter();
        let mut pauses = 0;
        let mut said = 0;
        wait.wait(|| loads.next(), |_| pauses += 1, |_| said += 1)
            .unwrap();
        assert_eq!((pauses, said), (2, 1));
        // No load average on this system: no wait.
        wait.wait(|| None, |_| panic!("paused"), |_| panic!("said"))
            .unwrap();
    }

    #[test]
    fn the_load_is_read_from_proc_loadavg_and_the_threads_from_cpuinfo() {
        assert_eq!(
            one_minute_load("31.52 20.10 10.00 3/1200 4567\n"),
            Some(31.52)
        );
        assert_eq!(one_minute_load(""), None);
        let cpuinfo = "processor\t: 0\nmodel name\t: x\n\nprocessor\t: 1\nmodel name\t: x\n";
        assert_eq!(cpuinfo_threads(cpuinfo), 2);
    }

    #[test]
    fn a_wsl_socket_timeout_before_blender_starts_is_retried() {
        let timeout = "<3>WSL (12) ERROR: UtilAcceptVsock:271: accept4 failed 110\n";
        assert!(wsl_launch_failed(timeout));
        // Once Blender printed its banner it ran: its own failure is reported, not retried.
        assert!(!wsl_launch_failed(&format!(
            "{timeout}Blender 4.5.10 LTS\nError: ..."
        )));
        assert!(!wsl_launch_failed("Blender 4.5.10 LTS\nTraceback ..."));
    }

    #[test]
    fn a_failure_shows_the_scripts_own_error_first() {
        let log = Path::new("/out/.work/export.log");
        let output = "Blender 4.5\nnoise\nAMPER_ART_ERROR export: clip walk: no action named walk\nTraceback\n";
        assert_eq!(
            failure(output, log),
            "export: clip walk: no action named walk"
        );
        let crash = (0..40).map(|i| format!("line {i}\n")).collect::<String>();
        let message = failure(&crash, log);
        assert!(
            message.starts_with("Blender failed. Last lines of /out/.work/export.log:\nline 15\n")
        );
        assert!(message.ends_with("line 39"));
    }
}
