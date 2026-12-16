use amper_client_core::Error;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{
    fs,
    path::{Path, PathBuf},
};
pub(crate) struct Job {
    process: Child,
    start: Instant,
    log: fs::File,
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.try_wait();
    }
}
impl Job {
    pub(crate) fn poll(&mut self) -> Result<Option<String>, Error> {
        use std::io::{Read, Seek, SeekFrom};
        if let Some(status) = self.process.try_wait()? {
            if status.success() {
                return Ok(Some("Export complete".into()));
            }
            let mut bytes = Vec::new();
            (&mut self.log).take(2048).read_to_end(&mut bytes)?;
            let len = self.log.metadata()?.len();
            if len > 2048 {
                self.log
                    .seek(SeekFrom::Start(len.saturating_sub(2048).max(2048)))?;
                self.log.read_to_end(&mut bytes)?;
            }
            let error = String::from_utf8_lossy(&bytes);
            let mut lines = error.lines().filter(|s| !s.is_empty());
            let first = lines.next().unwrap_or_default();
            let last = lines.next_back().unwrap_or_default();
            return Ok(Some(format!("Export {status}  {first}  {last}")));
        }
        if self.start.elapsed() > Duration::from_secs(900) {
            return Err("Export timed out after 15 minutes".into());
        }
        Ok(None)
    }
}
#[allow(
    clippy::disallowed_methods,
    reason = "bound the lifetime of an editor subprocess"
)]
pub(crate) fn start(
    root: &Path,
    platform: &str,
    args: &str,
    program: PathBuf,
) -> Result<Job, Error> {
    let log = tempfile::NamedTempFile::new()?;
    let reader = log.reopen()?;
    let process = Command::new(program)
        .current_dir(root)
        .args(["export", platform])
        .args(arguments(args)?)
        .stdin(Stdio::null())
        .stderr(log.into_file())
        .spawn()?;
    Ok(Job {
        process,
        start: Instant::now(),
        log: reader,
    })
}

/// Preserve quoted spaces without invoking a shell or expanding variables.
pub(crate) fn arguments(line: &str) -> Result<Vec<String>, Error> {
    let mut result = vec![];
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    for ch in line.chars() {
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '"' | '\'') {
            quote = Some(ch);
            started = true;
        } else if quote.is_none() && ch.is_whitespace() {
            if started {
                result.push(std::mem::take(&mut arg));
                started = false;
            }
        } else {
            arg.push(ch);
            started = true;
        }
    }
    if quote.is_some() {
        return Err("Close the quote in the export arguments".into());
    }
    if started {
        result.push(arg);
    }
    Ok(result)
}

#[test]
fn quoted_arguments_are_passed_literally() {
    assert_eq!(
        arguments(r#"--out "my build" --tag '$HOME'"#).unwrap(),
        ["--out", "my build", "--tag", "$HOME"]
    );
    assert!(arguments("--out 'broken").is_err());
}
