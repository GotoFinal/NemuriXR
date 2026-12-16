// The scripts folder: which scripts exist, which should run, and their state.
//
// `tick()` (called about once a second) rescans the folder and reconciles:
// an enabled script that isn't running is started, a running one whose file
// changed is reloaded, a disabled or deleted one is stopped. A script that
// failed stays failed until its file changes, you press Reload, or you switch
// it off and on again. One that errored repeatedly is also switched off in the
// config (through the host) so it doesn't come back on the next launch.
//
// Settings: what a script declared with `settings { … }` is remembered per
// file version (from its last run, or a dry run of its top level when it's
// switched off). Saving settings reloads the script through `reload_after`,
// which debounces: a newer request for the same script pushes the restart back.
// Live settings (`on_change` / `live = true`) and buttons don't restart it:
// they go to the running script through `control`.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::events::{Event, EventKind, Stamped};
use crate::host::ScriptHost;
use crate::log_buffer::LogBuffer;
use crate::runtime::{Control, Limits, Outcome, ScriptAlert, ScriptRunner};
use crate::settings::Declared;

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
    /// Raised with `alert` and not cleared yet.
    pub alerts: Vec<ScriptAlert>,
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
    failed_at_ms: Option<i64>,
    /// Switched off by the repeated-error limit, not by the user.
    auto_disabled: bool,
    /// What this file version's top level declared (last run or dry run).
    declared: Option<(FileSig, Declared)>,
}

pub struct ScriptManager {
    dir: PathBuf,
    host: Arc<dyn ScriptHost>,
    limits: Limits,
    log: Arc<LogBuffer>,
    entries: Mutex<BTreeMap<String, Entry>>,
    /// Debounced restarts (`reload_after`): file → when.
    pending_reloads: Mutex<BTreeMap<String, Instant>>,
}

const SYSTEM: &str = "scripts";

impl ScriptManager {
    pub fn new(dir: PathBuf, host: Arc<dyn ScriptHost>, limits: Limits) -> Arc<Self> {
        Arc::new(ScriptManager {
            dir,
            host,
            limits,
            log: Arc::new(LogBuffer::new()),
            entries: Mutex::new(BTreeMap::new()),
            pending_reloads: Mutex::new(BTreeMap::new()),
        })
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
        let due: Vec<String> = {
            let mut p = self.pending_reloads.lock().unwrap();
            let now = Instant::now();
            let due: Vec<String> = p.iter().filter(|(_, t)| **t <= now).map(|(f, _)| f.clone()).collect();
            for f in &due {
                p.remove(f);
            }
            due
        };
        let files = self.scan();
        let mut entries = self.entries.lock().unwrap();
        for f in &due {
            if let Some(e) = entries.get_mut(f) {
                if e.run.is_some() {
                    self.log.push(f, "info", "settings changed; reloading");
                }
                Self::restart(e);
            }
        }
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
        Self::remember_declared(e);
        e.run = None;
        match outcome {
            Outcome::Stopped => e.status = Some(ScriptStatus::Stopped),
            Outcome::Error { message, disabled } => {
                e.status = Some(ScriptStatus::Error);
                e.last_error = Some(message);
                e.failed_sig = e.sig;
                e.failed_at_ms = Some(crate::wall_ms());
                if disabled {
                    self.host.disable_script(name);
                    e.was_enabled = false;
                    e.auto_disabled = true;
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
        e.failed_at_ms = None;
        e.auto_disabled = false;
        e.status = Some(ScriptStatus::Running);
        e.started_at_ms = Some(crate::wall_ms());
        e.run = Some(ScriptRunner::start(name, source, self.host.clone(), self.limits.clone(), self.log.clone()));
    }

    fn fail(&self, name: &str, e: &mut Entry, sig: FileSig, message: String) {
        self.log.push(name, "error", message.clone());
        e.status = Some(ScriptStatus::Error);
        e.last_error = Some(message);
        e.failed_sig = Some(sig);
        e.failed_at_ms = Some(crate::wall_ms());
    }

    /// Keep what the running script declared for its file version.
    fn remember_declared(e: &mut Entry) {
        if let (Some(sig), Some(d)) = (e.sig, e.run.as_ref().and_then(ScriptRunner::declared)) {
            e.declared = Some((sig, d));
        }
    }

    /// Stop it and forget the failed state, so the next reconcile starts it
    /// again (if it's enabled).
    fn restart(e: &mut Entry) {
        if let Some(r) = e.run.take() {
            r.stop();
        }
        e.failed_sig = None;
        e.sig = None;
    }

    /// Restart one script (or all), clearing a failed state.
    pub fn reload(&self, file: Option<&str>) {
        {
            let mut entries = self.entries.lock().unwrap();
            for (name, e) in entries.iter_mut() {
                if file.is_some_and(|f| f != name) {
                    continue;
                }
                Self::restart(e);
            }
        }
        self.tick();
    }

    /// Restart `file` once `delay` has passed without another request for it
    /// (debounced; done by `tick`). Used when its settings change.
    pub fn reload_after(&self, file: &str, delay: Duration) {
        self.pending_reloads.lock().unwrap().insert(file.to_string(), Instant::now() + delay);
    }

    /// Hand a button press or a live setting's new value to `file` while it
    /// runs. Err (with why) if it isn't running.
    pub fn control(&self, file: &str, c: Control) -> Result<(), String> {
        let mut entries = self.entries.lock().unwrap();
        let Some(e) = entries.get_mut(file) else { return Err(format!("no script named {file}")) };
        self.reap(file, e);
        match &e.run {
            Some(r) => r.control(c),
            None => Err("the script isn't running".into()),
        }
    }

    /// When the next debounced restart is due (so the caller can tick then).
    pub fn next_reload(&self) -> Option<Instant> {
        self.pending_reloads.lock().unwrap().values().min().copied()
    }

    /// What `file` declares with `settings { … }`. From the running script
    /// (waiting up to 2 s for its top level), else from the last run of the
    /// same file version, else from a dry run of the top level (see
    /// `ScriptRunner::probe`). `Err` if there's no such script.
    pub fn settings(&self, file: &str) -> Result<Declared, String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let sig = loop {
            let mut entries = self.entries.lock().unwrap();
            let Some(e) = entries.get_mut(file) else { return Err(format!("no script named {file}")) };
            self.reap(file, e);
            if let Some(r) = &e.run {
                if let Some(d) = r.declared() {
                    Self::remember_declared(e);
                    return Ok(d);
                }
                if Instant::now() < deadline {
                    drop(entries);
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                return Err("the script is still starting; try again".into());
            }
            match (&e.declared, e.sig) {
                (Some((s, d)), Some(sig)) if *s == sig => return Ok(d.clone()),
                _ => break e.sig,
            }
        };
        // Dry run, without holding the lock.
        let path = self.dir.join(file);
        let source = match std::fs::symlink_metadata(&path) {
            Ok(md) if md.is_file() && md.len() <= crate::MAX_SCRIPT_BYTES => std::fs::read_to_string(&path).map_err(|e| e.to_string()),
            Ok(_) => Err("not a script file (or too large)".to_string()),
            Err(e) => Err(e.to_string()),
        };
        let declared = match source {
            Ok(src) => ScriptRunner::probe(file, src, self.host.script_settings(file))
                .unwrap_or(Declared { schema: None, error: Some("reading the settings took too long".into()) }),
            Err(e) => Declared { schema: None, error: Some(format!("can't read the file: {e}")) },
        };
        if let Some(sig) = sig {
            if let Some(e) = self.entries.lock().unwrap().get_mut(file) {
                if e.sig == Some(sig) {
                    e.declared = Some((sig, declared.clone()));
                }
            }
        }
        Ok(declared)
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
                alerts: e.run.as_ref().map(ScriptRunner::alerts).unwrap_or_default(),
            });
        }
        out
    }

    /// What needs the user's attention: the alerts of running scripts, and
    /// scripts that should be running but failed (or that the repeated-error
    /// limit switched off). A failure has an empty `key`.
    pub fn alerts(&self) -> Vec<ScriptAlert> {
        let mut entries = self.entries.lock().unwrap();
        let mut out = Vec::new();
        for (name, e) in entries.iter_mut() {
            self.reap(name, e);
            if let Some(r) = &e.run {
                out.extend(r.alerts());
            }
            if e.status == Some(ScriptStatus::Error) && (e.auto_disabled || self.host.script_enabled(name)) {
                out.push(ScriptAlert {
                    file: name.clone(),
                    key: String::new(),
                    text: e.last_error.clone().unwrap_or_else(|| "failed".into()),
                    since_ms: e.failed_at_ms.unwrap_or_default(),
                });
            }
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
