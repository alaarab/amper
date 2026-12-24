//! Updates a stand-in game with real processes on a real disk, for the cases a test cannot time:
//! a normal update, an old game that takes more than a minute to close, and programs killed
//! between the steps. Takes a few minutes and needs no network. Run it on Windows before a
//! release that touches the swap:
//!
//! `cargo run -p amper_update --example real_swap`
//!
//! This program copies itself as the game. The last byte of a copy says which release it is.

use amper_update::{FILES_PREFIX, Manifest, Release, Response, apply, download, plan, recover};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const GAME: &str = if cfg!(windows) { "game.exe" } else { "game" };
const LOG: &str = "log.txt";
/// Enough that placing them takes a while.
const FILES: usize = 40;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match &args[..] {
        [] => trial(),
        [release, seconds] => game(Path::new(release), seconds.parse()?),
        _ => Err("run it without arguments".into()),
    }
}

/// Starts, updates itself from `release` if it can, and stays open for `seconds` after that.
fn game(release: &Path, seconds: u64) -> Result<()> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or("no folder")?;
    let name = exe.file_name().ok_or("no name")?.to_string_lossy();
    note(dir, &format!("start {} {name}", std::process::id()))?;
    if let Err(error) = recover(dir) {
        note(dir, &format!("cannot start: {error}"))?;
        return Err(error.into());
    }
    // From here on a real game reads its files.
    let version = installed(dir)?;
    note(dir, &format!("plays {version}"))?;
    let release = Release::new(release);
    let remote = release.manifest()?;
    let plan = plan(dir, &remote)?;
    if plan.is_empty() {
        return Ok(());
    }
    download(
        dir,
        &plan,
        &mut |entry, out| match release.get(&format!("{FILES_PREFIX}{}", entry.sha256), &[]) {
            Some(Response::File { path, .. }) => out.write_all(&fs::read(path)?),
            _ => Err(io::ErrorKind::NotFound.into()),
        },
        &mut |_| {},
    )?;
    if let Err(error) = apply(dir, &remote, &plan) {
        return note(dir, &format!("no update: {error}"));
    }
    note(dir, "applied")?;
    amper_update::relaunch(&exe, std::env::args_os().skip(1), &[])?;
    thread::sleep(Duration::from_secs(seconds));
    note(dir, "closes")
}

fn note(dir: &Path, line: &str) -> Result<()> {
    let mut log = fs::File::options()
        .create(true)
        .append(true)
        .open(dir.join(LOG))?;
    // One write, because two programs share the file.
    log.write_all(format!("{line}\n").as_bytes())?;
    Ok(())
}

/// The release in `dir`. Files of two releases are an error.
fn installed(dir: &Path) -> Result<char> {
    let version = |path: PathBuf| -> Result<char> {
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(char::from(*bytes.last().ok_or("an empty file")?))
    };
    let program = version(dir.join(GAME))?;
    for n in 0..FILES {
        let file = version(dir.join(format!("data/{n}.pak")))?;
        if file != program {
            let mixed = format!("MIXED: the program is {program} and file {n} is {file}");
            note(dir, &mixed)?;
            return Err(mixed.into());
        }
    }
    Ok(program)
}

struct Trial {
    root: PathBuf,
    installs: usize,
}

impl Trial {
    fn release(&self, version: char) -> PathBuf {
        self.root.join(format!("release{version}"))
    }

    fn make_release(&self, version: char) -> Result<()> {
        let files = self.release(version).join("files");
        fs::create_dir_all(files.join("data"))?;
        let program = std::env::current_exe()?;
        // The copy keeps the right to run.
        fs::copy(&program, files.join(GAME))?;
        let mut program = fs::File::options().append(true).open(files.join(GAME))?;
        write!(program, "{version}")?;
        for n in 0..FILES {
            let contents = format!("{}{version}", n.to_string().repeat(20_000));
            fs::write(files.join(format!("data/{n}.pak")), contents)?;
        }
        let manifest = Manifest::scan(&files, &version.to_string(), |_| false)?;
        fs::write(
            self.release(version).join("manifest.json"),
            manifest.to_json(),
        )?;
        Ok(())
    }

    /// A new install of the first release.
    fn install(&mut self) -> Result<PathBuf> {
        self.installs += 1;
        let dir = self.root.join(format!("install{}", self.installs));
        let from = self.release('1');
        fs::create_dir_all(dir.join("data"))?;
        fs::copy(from.join("files").join(GAME), dir.join(GAME))?;
        for n in 0..FILES {
            let file = format!("data/{n}.pak");
            fs::copy(from.join("files").join(&file), dir.join(&file))?;
        }
        fs::copy(from.join("manifest.json"), dir.join("update-manifest.json"))?;
        Ok(dir)
    }

    fn start(&self, dir: &Path, seconds: u64) -> Result<Child> {
        let child = Command::new(dir.join(GAME))
            .arg(self.release('2'))
            .arg(seconds.to_string())
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(child)
    }

    /// Plays until every program has closed, and returns what they noted.
    fn play(&self, dir: &Path, seconds: u64) -> Result<Vec<String>> {
        ended(self.start(dir, seconds)?)?;
        log(dir)
    }
}

/// Waits for this program and all it started: they share the pipe that this reads to its end.
fn ended(mut child: Child) -> Result<()> {
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_end(&mut Vec::new())?;
    }
    child.wait()?;
    Ok(())
}

fn log(dir: &Path) -> Result<Vec<String>> {
    let log = fs::read_to_string(dir.join(LOG)).unwrap_or_default();
    if log.contains("MIXED") || log.contains("cannot start") {
        return Err(log.into());
    }
    Ok(log.lines().map(str::to_owned).collect())
}

fn check(ok: bool, what: &str, log: &[String]) -> Result<()> {
    if ok {
        println!("ok: {what}");
        Ok(())
    } else {
        Err(format!("FAILED: {what}\n{}", log.join("\n")).into())
    }
}

fn kill(process: &str) -> Result<()> {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("taskkill");
        command.args(["/F", "/PID"]);
        command
    } else {
        let mut command = Command::new("kill");
        command.arg("-9");
        command
    };
    // It may have ended by itself a moment ago.
    command.arg(process).output()?;
    Ok(())
}

/// Waits up to a minute for `ready`.
fn until(mut ready: impl FnMut() -> bool) -> bool {
    (0..60_000).any(|_| {
        let done = ready();
        if !done {
            thread::sleep(Duration::from_millis(1));
        }
        done
    })
}

fn trial() -> Result<()> {
    let root = std::env::temp_dir().join(format!("amper-real-swap-{}", std::process::id()));
    fs::create_dir(&root)?;
    println!("in {}", root.display());
    let mut trial = Trial { root, installs: 0 };
    trial.make_release('1')?;
    trial.make_release('2')?;

    let dir = trial.install()?;
    let log1 = trial.play(&dir, 1)?;
    let updated = log1.last().is_some_and(|line| line == "plays 2") || !cfg!(windows);
    check(
        updated && installed(&dir)? == '2',
        "a normal update ends in the new release",
        &log1,
    )?;

    let dir = trial.install()?;
    let log2 = trial.play(&dir, 75)?;
    // Windows gives up after a minute and the old release stays. Elsewhere nothing has to wait.
    let stays = if cfg!(windows) { '1' } else { '2' };
    check(
        installed(&dir)? == stays,
        "an old game that closes after 75 seconds leaves a whole release",
        &log2,
    )?;
    let log2 = trial.play(&dir, 0)?;
    check(
        installed(&dir)? == '2',
        "and the next start brings the new one",
        &log2,
    )?;

    // The game itself is killed, a little later each time, from the moment the swap begins.
    let journal = "update-manifest.json.pending";
    let mut halfway = 0;
    for delay in 0..30 {
        let dir = trial.install()?;
        let mut child = trial.start(&dir, 0)?;
        if !until(|| dir.join(journal).exists() || matches!(child.try_wait(), Ok(Some(_)))) {
            return Err("the update never began".into());
        }
        thread::sleep(Duration::from_millis(delay * 4));
        let _ = child.kill();
        ended(child)?;
        halfway += usize::from(dir.join(journal).exists());
        trial.play(&dir, 0)?;
        let log = trial.play(&dir, 0)?;
        if installed(&dir)? != '2' || dir.join(journal).exists() {
            return check(false, &format!("killed after {} ms", delay * 4), &log);
        }
        fs::remove_dir_all(&dir)?;
    }
    check(
        halfway >= 5,
        &format!("30 killed games recover, {halfway} of them cut off in the middle"),
        &[],
    )?;

    // The new program is killed while it waits for the old one, or while it takes over.
    if cfg!(windows) {
        for delay in 0..20 {
            let dir = trial.install()?;
            let child = trial.start(&dir, 1)?;
            let mut waiting = None;
            until(|| {
                let log = fs::read_to_string(dir.join(LOG)).unwrap_or_default();
                waiting = (log.lines())
                    .find(|line| line.starts_with("start") && line.ends_with(".update-new"))
                    .and_then(|line| line.split(' ').nth(1).map(str::to_owned));
                waiting.is_some()
            });
            let waiting = waiting.ok_or("no program waited")?;
            thread::sleep(Duration::from_millis(delay * 75));
            kill(&waiting)?;
            ended(child)?;
            trial.play(&dir, 0)?;
            let log = trial.play(&dir, 0)?;
            if installed(&dir)? != '2' || dir.join(journal).exists() {
                let what = format!("waiting program killed after {} ms", delay * 75);
                return check(false, &what, &log);
            }
            fs::remove_dir_all(&dir)?;
        }
        println!("ok: 20 killed waiting programs recover");
    }
    fs::remove_dir_all(&trial.root)?;
    println!("all passed");
    Ok(())
}
