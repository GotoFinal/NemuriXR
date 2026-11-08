// The scripts folder: which scripts exist, which should run, and their state.
//
// `tick()` (called about once a second) rescans the folder and reconciles:
// an enabled script that isn't running is started, a running one whose file
// changed is reloaded, a disabled or deleted one is stopped. A script that
// failed stays failed until its file changes, you press Reload, or you switch
// it off and on again. One that errored repeatedly is also switched off in the
// config (through the host) so it doesn't come back on the next launch.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::events::{Event, EventKind, Stamped};
use crate::host::ScriptHost;
use crate::log_buffer::LogBuffer;
use crate::runtime::{Limits, Outcome, ScriptRunner};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStatus {
    Running,
    Stopped,
    Error,
}

/// One script, for the UI.
#[derive(Clone, Debug, Serialize)]
pub struct ScriptInfo {
    pub file: String,
    pub enabled: bool,
    pub status: ScriptStatus,
    pub last_error: Option<String>,
    pub started_at_ms: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileSig {
    mtime: Option<SystemTime>,
    len: u64,
}

#[derive(Default)]
struct Entry {
    sig: Option<FileSig>,
    run: Option<ScriptRunner>,
    status: Option<ScriptStatus>,
    last_error: Option<String>,
    /// The file version that failed (not retried until it changes).
    failed_sig: Option<FileSig>,
    was_enabled: bool,
    started_at_ms: Option<i64>,
}

pub struct ScriptManager {
    dir: PathBuf,
    host: Arc<dyn ScriptHost>,
    limits: Limits,
    log: Arc<LogBuffer>,
    entries: Mutex<BTreeMap<String, Entry>>,
}

const SYSTEM: &str = "scripts";

impl ScriptManager {
    pub fn new(dir: PathBuf, host: Arc<dyn ScriptHost>, limits: Limits) -> Arc<Self> {
        Arc::new(ScriptManager { dir, host, limits, log: Arc::new(LogBuffer::new()), entries: Mutex::new(BTreeMap::new()) })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn log(&self) -> &Arc<LogBuffer> {
        &self.log
    }

    /// Create the (empty) scripts folder if it doesn't exist yet. Returns
    /// true if it was created.
    pub fn ensure_dir(&self) -> bool {
        if self.dir.exists() {
            return false;
        }
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            self.log.push(SYSTEM, "error", format!("can't create {}: {e}", self.dir.display()));
            return false;
        }
        self.log.push(SYSTEM, "info", format!("created {}", self.dir.display()));
        true
    }

    fn scan(&self) -> BTreeMap<String, FileSig> {
        let mut out = BTreeMap::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return out };
        for e in rd.flatten() {
            let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
            if !crate::valid_script_name(&name) {
                continue;
            }
            // symlink_metadata: don't follow links out of the folder.
            let Ok(md) = std::fs::symlink_metadata(e.path()) else { continue };
            if !md.is_file() {
                continue;
            }
            out.insert(name, FileSig { mtime: md.modified().ok(), len: md.len() });
        }
        out
    }

    /// Rescan + reconcile (see the module docs).
    pub fn tick(&self) {
        let files = self.scan();
        let mut entries = self.entries.lock().unwrap();
        // Gone from disk.
        entries.retain(|name, e| {
            if files.contains_key(name) {
                return true;
            }
            if let Some(r) = e.run.take() {
                r.stop();
                self.log.push(name, "info", "file removed; stopped");
            }
            false
        });
        for (name, sig) in files {
            let e = entries.entry(name.clone()).or_default();
            self.reap(&name, e);
            let enabled = self.host.script_enabled(&name);
            if !enabled {
                if let Some(r) = e.run.take() {
                    r.stop();
                }
                if e.status == Some(ScriptStatus::Running) || e.status.is_none() {
                    e.status = Some(ScriptStatus::Stopped);
                }
                e.was_enabled = false;
                e.sig = Some(sig);
                continue;
            }
            if !e.was_enabled {
                e.failed_sig = None; // switched (back) on: try again
                e.was_enabled = true;
            }
            let changed = e.sig.is_some_and(|s| s != sig);
            e.sig = Some(sig);
            if e.run.is_some() && changed {
                self.log.push(&name, "info", "file changed; reloading");
                if let Some(r) = e.run.take() {
                    r.stop();
                }
            }
            if e.run.is_none() && e.failed_sig != Some(sig) {
                self.start(&name, e, sig);
            }
        }
    }

    /// Collect a finished thread's outcome.
    fn reap(&self, name: &str, e: &mut Entry) {
        let Some(outcome) = e.run.as_ref().and_then(ScriptRunner::outcome) else { return };
        e.run = None;
        match outcome {
            Outcome::Stopped => e.status = Some(ScriptStatus::Stopped),
            Outcome::Error { message, disabled } => {
                e.status = Some(ScriptStatus::Error);
                e.last_error = Some(message);
                e.failed_sig = e.sig;
                if disabled {
                    self.host.disable_script(name);
                    e.was_enabled = false;
                }
            }
        }
    }

    fn start(&self, name: &str, e: &mut Entry, sig: FileSig) {
        if sig.len > crate::MAX_SCRIPT_BYTES {
            self.fail(name, e, sig, format!("file is larger than {} KiB", crate::MAX_SCRIPT_BYTES / 1024));
            return;
        }
        let source = match std::fs::read_to_string(self.dir.join(name)) {
            Ok(s) => s,
            Err(err) => {
                self.fail(name, e, sig, format!("can't read the file: {err}"));
                return;
            }
        };
        e.last_error = None;
        e.status = Some(ScriptStatus::Running);
        e.started_at_ms = Some(crate::wall_ms());
        e.run = Some(ScriptRunner::start(name, source, self.host.clone(), self.limits.clone(), self.log.clone()));
    }

    fn fail(&self, name: &str, e: &mut Entry, sig: FileSig, message: String) {
        self.log.push(name, "error", message.clone());
        e.status = Some(ScriptStatus::Error);
        e.last_error = Some(message);
        e.failed_sig = Some(sig);
    }

    /// Restart one script (or all), clearing a failed state.
    pub fn reload(&self, file: Option<&str>) {
        {
            let mut entries = self.entries.lock().unwrap();
            for (name, e) in entries.iter_mut() {
                if file.is_some_and(|f| f != name) {
                    continue;
                }
                if let Some(r) = e.run.take() {
                    r.stop();
                }
                e.failed_sig = None;
                e.sig = None;
            }
        }
        self.tick();
    }

    /// Stop everything (app quitting).
    pub fn stop_all(&self) {
        self.shutdown(Duration::ZERO);
    }

    /// Stop everything and wait up to `timeout` for the scripts to wind down
    /// (so `#` parameters a script was holding get restored before exit).
    pub fn shutdown(&self, timeout: Duration) {
        let runners: Vec<ScriptRunner> = self.entries.lock().unwrap().values_mut().filter_map(|e| e.run.take()).collect();
        for r in &runners {
            r.stop();
        }
        let end = Instant::now() + timeout;
        while Instant::now() < end && runners.iter().any(|r| r.outcome().is_none()) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn list(&self) -> Vec<ScriptInfo> {
        let mut entries = self.entries.lock().unwrap();
        let mut out = Vec::new();
        for (name, e) in entries.iter_mut() {
            self.reap(name, e);
            let status = e.status.unwrap_or(ScriptStatus::Stopped);
            out.push(ScriptInfo {
                file: name.clone(),
                enabled: self.host.script_enabled(name),
                status,
                last_error: e.last_error.clone(),
                started_at_ms: e.run.as_ref().and(e.started_at_ms),
            });
        }
        out
    }

    /// Is any script running (and subscribed to `kind`, if given)?
    pub fn any_running(&self, kind: Option<EventKind>) -> bool {
        self.entries
            .lock()
            .unwrap()
            .values()
            .filter_map(|e| e.run.as_ref())
            .any(|r| r.outcome().is_none() && kind.is_none_or(|k| r.subscribed(k)))
    }

    /// Deliver an event (stamped now) to every running script that handles it.
    pub fn emit(&self, event: Event) {
        self.emit_stamped(Stamped { at_ms: crate::wall_ms(), event });
    }

    pub fn emit_stamped(&self, ev: Stamped) {
        for e in self.entries.lock().unwrap().values() {
            if let Some(r) = &e.run {
                r.send(&ev);
            }
        }
    }
}

impl Drop for ScriptManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}
