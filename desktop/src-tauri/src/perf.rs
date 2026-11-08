// Per-phase Performance: apply render scale / frame-rate cap / refresh rate on
// phase changes through the `vrctl` helper CLI.
//
// - No shell: `vrctl` is run directly with fixed subcommand words and one
//   validated integer (see `nemurixr_core::perf`).
// - A single worker thread runs the jobs in order, so quick phase changes
//   can't interleave their calls, and each plan is made against what was
//   actually applied so far.
// - Failures (vrctl missing, non-zero exit, timeout) are logged and published
//   in the live state for the status bar; they never take the engine down.
// - Not libmonado: the Monado build in use speaks a newer, non-upstream IPC
//   protocol, so only `vrctl` is called.
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nemurixr_core::config::PerformanceConfig;
use nemurixr_core::perf::{plan, PerfStep};
use nemurixr_core::state::PerformanceState;
use nemurixr_core::SleepPhase;

/// Longest a single vrctl call may take before it's killed.
const CALL_TIMEOUT: Duration = Duration::from_secs(4);
/// How long quitting waits for the wake-up restore.
const QUIT_WAIT: Duration = Duration::from_secs(6);

struct Job {
    cfg: PerformanceConfig,
    from: SleepPhase,
    to: SleepPhase,
    /// Preview ("Apply now"): ignore the feature switch.
    force: bool,
    /// Signalled when the job has run (quit waits on it).
    done: Option<Sender<()>>,
}

/// Handle to the performance worker (cheap to clone).
#[derive(Clone)]
pub struct Perf {
    tx: Sender<Job>,
    status: Arc<Mutex<PerformanceState>>,
}

impl Perf {
    pub fn spawn() -> Self {
        let (tx, rx) = channel::<Job>();
        let status = Arc::new(Mutex::new(PerformanceState::default()));
        let st = status.clone();
        std::thread::spawn(move || {
            for job in rx {
                run_job(&job, &st);
                if let Some(done) = job.done {
                    let _ = done.send(());
                }
            }
        });
        Perf { tx, status }
    }

    /// Queue the changes for a phase transition (non-blocking).
    pub fn transition(&self, cfg: &PerformanceConfig, from: SleepPhase, to: SleepPhase) {
        let _ = self.tx.send(Job { cfg: cfg.clone(), from, to, force: false, done: None });
    }

    /// Apply phase `to`'s values now, regardless of the feature switch.
    pub fn preview(&self, cfg: &PerformanceConfig, from: SleepPhase, to: SleepPhase) {
        let _ = self.tx.send(Job { cfg: cfg.clone(), from, to, force: true, done: None });
    }

    /// Best-effort restore of the Awake values when the app quits mid-sleep.
    /// Waits (bounded) for queued jobs and the restore to finish.
    pub fn restore_awake_blocking(&self, cfg: &PerformanceConfig, from: SleepPhase) {
        let (done_tx, done_rx) = channel();
        let job = Job { cfg: cfg.clone(), from, to: SleepPhase::Awake, force: false, done: Some(done_tx) };
        if self.tx.send(job).is_ok() && done_rx.recv_timeout(QUIT_WAIT).is_err() {
            log::warn!("performance: restoring the awake settings didn't finish before quitting");
        }
    }

    pub fn status(&self) -> PerformanceState {
        self.status.lock().unwrap().clone()
    }
}

fn run_job(job: &Job, status: &Arc<Mutex<PerformanceState>>) {
    let applied = status.lock().unwrap().applied.clone();
    let p = plan(&job.cfg, job.from, job.to, &applied, job.force);
    let mut errors: Vec<String> = p.rejected.iter().map(|r| format!("ignored invalid {r}")).collect();
    for e in &errors {
        log::warn!("performance: {e}");
    }
    if p.steps.is_empty() {
        if !errors.is_empty() {
            status.lock().unwrap().error = Some(errors.join("; "));
        }
        return;
    }
    let bin = match resolve_vrctl(&job.cfg.vrctl_path) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("performance: {e}");
            status.lock().unwrap().error = Some(e);
            return;
        }
    };
    log::info!("performance: {:?} -> {:?}: {:?}", job.from, job.to, p.steps);
    for step in p.steps {
        match run_vrctl(&bin, step) {
            Ok(()) => status.lock().unwrap().applied.record(step),
            Err(e) => {
                log::warn!("performance: {e}");
                errors.push(e);
            }
        }
    }
    status.lock().unwrap().error = (!errors.is_empty()).then(|| errors.join("; "));
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

fn is_executable_file(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Find `vrctl`: the configured absolute path (a leading `~/` is expanded),
/// else the first `vrctl` on `$PATH` (absolute entries only), else
/// `~/.local/bin/vrctl`.
pub fn resolve_vrctl(configured: &str) -> Result<PathBuf, String> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let p = match configured.strip_prefix("~/") {
            Some(rest) => home().map(|h| h.join(rest)).ok_or("HOME is not set")?,
            None => PathBuf::from(configured),
        };
        if !p.is_absolute() {
            return Err(format!("the vrctl path must be absolute (got {configured:?})"));
        }
        return if is_executable_file(&p) { Ok(p) } else { Err(format!("vrctl not found or not executable at {}", p.display())) };
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path).filter(|d| d.is_absolute()) {
            let c = dir.join("vrctl");
            if is_executable_file(&c) {
                return Ok(c);
            }
        }
    }
    if let Some(c) = home().map(|h| h.join(".local/bin/vrctl")) {
        if is_executable_file(&c) {
            return Ok(c);
        }
    }
    Err("vrctl not found (looked on $PATH and in ~/.local/bin); set its path under Performance".to_string())
}

/// Run one vrctl call (no shell), bounded by `CALL_TIMEOUT`.
fn run_vrctl(bin: &Path, step: PerfStep) -> Result<(), String> {
    let args = step.args();
    let shown = format!("vrctl {}", args.join(" "));
    let mut child = Command::new(bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run {}: {e}", bin.display()))?;
    let deadline = Instant::now() + CALL_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{shown} timed out"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => return Err(format!("{shown}: {e}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut stderr = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = (&mut err).take(4096).read_to_string(&mut stderr);
    }
    let detail = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let code = status.code().map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
    Err(if detail.is_empty() { format!("{shown} failed ({code})") } else { format!("{shown} failed ({code}): {detail}") })
}
