//! Per-command output and timings. Only record outputs produced during this command.
use super::{Result, check::Measured, config::Budgets};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt::Arguments,
    path::Path,
    time::{Duration, Instant},
};

#[allow(
    clippy::disallowed_methods,
    reason = "CLI timings measure real Blender waits and step durations"
)]
fn start_timer() -> Instant {
    Instant::now()
}

#[derive(Serialize)]
struct Step {
    step: String,
    status: &'static str,
    elapsed_ms: u128,
    wait_ms: u128,
}

#[derive(Default, Serialize)]
pub(super) struct Summary {
    #[serde(skip)]
    pub(super) json: bool,
    #[serde(skip)]
    wait: Duration,
    #[serde(skip)]
    pub(super) quiet: bool,
    pub name: Option<String>,
    pub profile: Option<String>,
    pub provenance: Option<super::provenance::Record>,
    steps: Vec<Step>,
    pub measured: Option<Measured>,
    pub budgets: Option<Budgets>,
    pub problems: Vec<String>,
    artifacts: BTreeMap<String, String>,
    error: Option<String>,
}

impl Summary {
    /// Start a command summary, optionally reserving standard output for a final JSON record.
    pub fn new(json: bool) -> Self {
        Self {
            json,
            ..Self::default()
        }
    }

    pub(super) fn quiet() -> Self {
        Self {
            quiet: true,
            ..Self::default()
        }
    }

    /// Send progress to standard error in JSON mode or standard output in text mode, unless
    /// quiet.
    pub fn say(&self, message: Arguments<'_>) {
        if self.quiet {
            return;
        }
        if self.json {
            eprintln!("{message}");
        } else {
            println!("{message}");
        }
    }

    /// Record the latest output path for this artifact kind in JSON mode.
    pub fn artifact(&mut self, kind: &str, path: &Path) {
        if self.json {
            self.artifacts
                .insert(kind.into(), path.display().to_string());
        }
    }

    /// Sleep for the requested duration and charge the actual wait to the next step record.
    pub fn pause(&mut self, duration: Duration) {
        let start = start_timer();
        std::thread::sleep(duration);
        self.wait += start.elapsed();
    }

    /// Time a pipeline operation and record its success or failure and accumulated wait.
    ///
    /// # Errors
    ///
    /// Propagates the operation's error prefixed with the step name.
    pub fn step(&mut self, step: &str, run: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let start = start_timer();
        let result = run(self);
        let status = if result.is_ok() { "ok" } else { "failed" };
        self.record(step, status, start.elapsed());
        result.map_err(|error| format!("{step}: {error}"))
    }

    /// Explain why a step was omitted and record it as skipped.
    pub fn skip(&mut self, step: &str, message: &str) {
        self.say(format_args!("skipped: {message}"));
        self.skip_silently(step);
    }

    /// Record a skipped step with zero elapsed time without printing a message.
    pub fn skip_silently(&mut self, step: &str) {
        self.record(step, "skipped", Duration::ZERO);
    }

    fn record(&mut self, step: &str, status: &'static str, elapsed: Duration) {
        self.steps.push(Step {
            step: step.into(),
            status,
            elapsed_ms: elapsed.as_millis(),
            wait_ms: std::mem::take(&mut self.wait).as_millis(),
        });
    }

    /// Print any error and requested JSON summary. Returns exit status zero on success, or on
    /// error, one if the first recorded step was `doctor` and two otherwise.
    ///
    /// # Panics
    ///
    /// Panics if the requested JSON summary cannot be serialized.
    pub fn finish(mut self, result: Result<()>) -> std::process::ExitCode {
        use std::process::ExitCode;
        let code = match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("amper: art {error}");
                self.error = Some(error);
                if self.steps.first().is_some_and(|step| step.step == "doctor") {
                    ExitCode::FAILURE
                } else {
                    ExitCode::from(2)
                }
            }
        };
        if self.json {
            println!(
                "{}",
                serde_json::to_string(&self).expect("art summary is serializable")
            );
        }
        code
    }
}
