// One running script: a sandboxed Luau state on its own thread.
//
// Threading model. Each script has one thread, one Lua state and one inbox.
// Handlers (events, timers, debounced runs) never run concurrently, so `state`,
// globals and upvalues need no locking in scripts. The one place a script
// yields is a sanctioned wait — an `@sleep` (or the restore delay) inside
// `param_script`: while it waits, the thread keeps serving the inbox, calling
// newer handlers from inside the wait, so one of them can `debounce` the same
// key, which cancels the waiting run (like a CancellationTokenSource, or an
// `await` in C#). The cancelled run then unwinds with an abort error that
// `pcall` can't keep, so it can't send anything else.
//
// Why not coroutines (one scheduler for every script)? The waits happen inside
// a host function (`param_script` is Rust), and Luau can't yield across a Rust
// call; making it yield would mean splitting `param_script` into Lua and Rust
// halves, and a script's own `coroutine.wrap` would then swallow our yields.
// One thread per script keeps waits working anywhere — inside `pcall`, inside
// the script's own coroutines — and keeps one busy script from delaying the
// others. Waits nest (a handler that runs during a wait can wait too, up to
// `max_pump_depth`), so an outer wait can't finish before the inner one.
//
// Sandbox. The state only has Luau's safe libraries; `require`, `loadstring`,
// `getfenv`/`setfenv` are removed, `os` is cut to clock/time/date and `debug`
// to `traceback`. `Lua::sandbox` makes every library and the shared global
// table read-only; the script runs in its own environment table whose
// metatable is locked. Source is loaded as text only (never bytecode). Limits:
// a memory cap for the whole state, a step budget (Luau interrupts: function
// calls and loop iterations) and call depth per callback, a busy-time limit
// (excluding sanctioned waits and host lookups) and an overall cap (including
// them). An abort (cancelled, stopped, out of time or steps) is an error
// `pcall`, `xpcall` and `coroutine.resume` re-raise instead of returning; the
// interrupt keeps raising it and every host function refuses to run, so an
// aborted run can't do anything more. A script that errors repeatedly is
// stopped and switched off.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{FromLuaMulti, Function, IntoLuaMulti, Lua, LuaOptions, StdLib, Table, Value, Variadic, VmState};
use serde::Serialize;

use crate::events::{EventKind, Stamped};
use crate::host::ScriptHost;
use crate::log_buffer::LogBuffer;
use crate::param_script::{self, ParamOps};
use crate::settings::{self, Declared, Schema};
use crate::value::{OscValue, ParamType};
use crate::Interrupt;

/// Sandbox limits. `Default` is what the app uses; tests shrink them.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Steps per callback (top level, each handler, each timer run): Luau
    /// interrupts, which fire on function calls and loop iterations. 0 = no
    /// limit (the busy-time limit still applies).
    pub max_steps: u64,
    /// Call depth per callback; every Lua function, `pcall` and host function
    /// on the stack counts.
    pub max_call_depth: usize,
    /// Memory for the whole Lua state of one script, in bytes.
    pub max_memory: usize,
    /// Wall-clock limit per callback, not counting sanctioned waits
    /// (`param_script` sleeps) and host lookups (OSCQuery, VRChat API).
    pub busy_timeout: Duration,
    /// Wall-clock limit per callback including all waits.
    pub total_timeout: Duration,
    pub max_handlers: usize,
    pub max_timers: usize,
    pub min_every_ms: u64,
    pub max_timer_ms: u64,
    /// How deeply waits may nest while serving the inbox.
    pub max_pump_depth: u32,
    /// Stop + disable the script after this many errors…
    pub error_limit: usize,
    /// …within this window.
    pub error_window: Duration,
    pub inbox: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_steps: 1_000_000,
            max_call_depth: 200,
            max_memory: 8 * 1024 * 1024,
            busy_timeout: Duration::from_secs(2),
            total_timeout: Duration::from_secs(15 * 60),
            max_handlers: 64,
            max_timers: 64,
            min_every_ms: 50,
            max_timer_ms: 24 * 60 * 60 * 1000,
            max_pump_depth: 4,
            error_limit: 5,
            error_window: Duration::from_secs(5 * 60),
            inbox: 1024,
        }
    }
}

/// How a script's thread ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Stopped on request (disabled, reloaded, app quitting).
    Stopped,
    /// Didn't compile, failed at top level, or errored repeatedly. `disabled`
    /// = it tripped the repeated-error limit and should be switched off.
    Error { message: String, disabled: bool },
}

pub(crate) enum Msg {
    Event(Stamped),
    Control(Control),
    Stop,
}

/// Something done to a running script from the Scripts tab.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// A `button` setting was pressed: call its `on_click(cfg)`.
    Press(String),
    /// A live setting (`on_change` / `live = true`) has a new value: put it in
    /// the script's settings table and call its `on_change(new, old, cfg)`.
    Set { key: String, value: serde_json::Value },
}

/// A problem a script reported with `alert(key, text)`. The app shows it
/// prominently until the script clears it or stops.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScriptAlert {
    pub file: String,
    pub key: String,
    pub text: String,
    /// When the script first raised this key (a changed text keeps it).
    pub since_ms: i64,
}

const MAX_ALERTS_PER_SCRIPT: usize = 8;
const MAX_ALERT_KEY_CHARS: usize = 64;
const MAX_ALERT_TEXT_CHARS: usize = 300;

type Token = Arc<AtomicBool>;

/// Why a callback must end now. Raised as an error the script can't keep:
/// the `pcall` family re-raises it, and the interrupt raises it again.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Abort {
    Interrupt(Interrupt),
    /// Used up its step budget.
    Steps,
}

impl std::fmt::Display for Abort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Abort::Interrupt(Interrupt::Cancelled) => "cancelled by a newer run",
            Abort::Interrupt(Interrupt::Stopped) => "script stopped",
            Abort::Interrupt(Interrupt::Timeout) => "time limit",
            Abort::Steps => "step limit",
        })
    }
}

impl std::error::Error for Abort {}

fn abort(a: Abort) -> mlua::Error {
    mlua::Error::external(a)
}

fn runtime_err(msg: impl Into<String>) -> mlua::Error {
    mlua::Error::runtime(msg.into())
}

/// The abort inside an error, if it is one (however it got wrapped).
fn find_abort(e: &mlua::Error) -> Option<Abort> {
    match e {
        mlua::Error::ExternalError(x) => x.downcast_ref::<Abort>().copied(),
        mlua::Error::CallbackError { cause, .. }
        | mlua::Error::WithContext { cause, .. }
        | mlua::Error::BadArgument { cause, .. } => find_abort(cause),
        _ => None,
    }
}

fn is_memory_error(e: &mlua::Error) -> bool {
    match e {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::CallbackError { cause, .. }
        | mlua::Error::WithContext { cause, .. }
        | mlua::Error::BadArgument { cause, .. } => is_memory_error(cause),
        _ => false,
    }
}

/// Check the step budget, deadlines and call depth every this many interrupts.
const CHECK_EVERY: u64 = 32;

/// One callback invocation in progress.
struct Frame {
    token: Token,
    busy_deadline: Instant,
    hard_deadline: Instant,
    /// `Ctx::steps` when it started (moved forward by steps spent in waits).
    steps_start: u64,
    /// Stack depth below it (its own call depth is counted from here).
    depth_base: usize,
}

enum TimerKind {
    After,
    Every(Duration),
    Debounce(String),
}

struct Timer {
    id: i64,
    due: Instant,
    kind: TimerKind,
    f: Function,
    token: Token,
}

#[derive(Default)]
struct Timers {
    next_id: i64,
    list: Vec<Timer>,
    /// key → (pending timer id, or None while that run is executing; its token)
    debounce: HashMap<String, (Option<i64>, Token)>,
}

impl Timers {
    fn next_due(&self) -> Option<Instant> {
        self.list.iter().map(|t| t.due).min()
    }

    fn cancel_key(&mut self, key: &str) -> bool {
        match self.debounce.remove(key) {
            Some((pending, token)) => {
                token.store(true, Ordering::SeqCst);
                if let Some(id) = pending {
                    self.list.retain(|t| t.id != id);
                }
                true
            }
            None => false,
        }
    }

    fn cancel_id(&mut self, id: i64) -> bool {
        let Some(pos) = self.list.iter().position(|t| t.id == id) else { return false };
        let t = self.list.swap_remove(pos);
        if let TimerKind::Debounce(key) = &t.kind {
            self.cancel_key(key);
        }
        true
    }
}

/// What the runner handle and the script thread share.
struct Shared {
    name: String,
    log: Arc<LogBuffer>,
    stop: AtomicBool,
    subscribed: AtomicU32,
    /// What the top level declared (`None` until it has finished, or has
    /// called `settings`).
    declared: Mutex<Option<Declared>>,
    /// Raised with `alert`, by key.
    alerts: Mutex<BTreeMap<String, ScriptAlert>>,
}

impl Shared {
    fn subscribed(&self, kind: EventKind) -> bool {
        self.subscribed.load(Ordering::Relaxed) & kind.bit() != 0
    }
}

/// The script thread's own state (never leaves that thread).
struct Ctx {
    shared: Arc<Shared>,
    host: Arc<dyn ScriptHost>,
    limits: Limits,
    started_ms: i64,
    rx: Receiver<Msg>,
    handlers: RefCell<Vec<Vec<Function>>>,
    timers: RefCell<Timers>,
    frames: RefCell<Vec<Frame>>,
    depth: Cell<u32>,
    /// Interrupts so far (steps).
    steps: Cell<u64>,
    errors: RefCell<VecDeque<Instant>>,
    tripped: RefCell<Option<String>>,
    never: Token,
    /// Malformed `param_script` lines already warned about: line + text →
    /// (last warning, warnings suppressed since).
    bad_line_warns: RefCell<HashMap<String, (Instant, u32)>>,
    /// The top level is running (`settings` may be called).
    top_level: Cell<bool>,
    /// `settings` was called.
    settings_declared: Cell<bool>,
    /// What `settings` declared, the table it returned, and the `on_change` /
    /// `on_click` functions by key.
    schema: RefCell<Option<Arc<Schema>>>,
    cfg: RefCell<Option<Table>>,
    callbacks: RefCell<HashMap<String, Function>>,
}

/// Warn about the same malformed `param_script` line at most this often.
const BAD_LINE_WARN_EVERY: Duration = Duration::from_secs(60);

impl Ctx {
    fn push_log(&self, level: &'static str, text: impl Into<String>) {
        self.shared.log.push(&self.shared.name, level, text);
    }

    fn info(&self, text: impl Into<String>) {
        self.push_log("info", text);
    }

    fn warn(&self, text: impl Into<String>) {
        self.push_log("warn", text);
    }

    /// Report a skipped `param_script` line (script log + app log), at most
    /// once a minute per line so a list that runs often doesn't flood.
    fn warn_bad_line(&self, bad: &param_script::BadLine) {
        let key = format!("{}\u{0}{}", bad.line, bad.text);
        let now = Instant::now();
        let suppressed = {
            let mut seen = self.bad_line_warns.borrow_mut();
            if seen.len() > 256 {
                seen.clear();
            }
            match seen.get_mut(&key) {
                Some((last, n)) if now.duration_since(*last) < BAD_LINE_WARN_EVERY => {
                    *n += 1;
                    return;
                }
                Some((last, n)) => {
                    *last = now;
                    std::mem::take(n)
                }
                None => {
                    seen.insert(key, (now, 0));
                    0
                }
            }
        };
        let mut msg = format!("param_script: line {} {:?} skipped: {}", bad.line, bad.text, bad.error);
        if suppressed > 0 {
            msg.push_str(&format!(" (repeated {suppressed} more times)"));
        }
        self.warn(msg);
    }

    /// `alert(key, text)`: logged only when the text changes, since scripts
    /// typically re-raise the same alert on every check.
    fn raise_alert(&self, key: String, text: &str) -> mlua::Result<()> {
        check_alert_key(&key)?;
        let text: String = text.trim().chars().take(MAX_ALERT_TEXT_CHARS).collect();
        let mut alerts = self.shared.alerts.lock().unwrap();
        let since_ms = match alerts.get(&key) {
            Some(a) if a.text == text => return Ok(()),
            Some(a) => a.since_ms,
            None if alerts.len() >= MAX_ALERTS_PER_SCRIPT => {
                return Err(runtime_err(format!("alert(): at most {MAX_ALERTS_PER_SCRIPT} alerts at a time")));
            }
            None => self.host.now_ms(),
        };
        let file = self.shared.name.clone();
        alerts.insert(key.clone(), ScriptAlert { file, key, text: text.clone(), since_ms });
        drop(alerts);
        self.warn(format!("alert: {text}"));
        Ok(())
    }

    fn clear_alert(&self, key: &str) {
        let removed = self.shared.alerts.lock().unwrap().remove(key);
        if let Some(a) = removed {
            self.info(format!("alert cleared: {}", a.text));
        }
    }

    fn stopping(&self) -> bool {
        self.shared.stop.load(Ordering::SeqCst)
    }

    fn set_stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }

    /// Has the current run been cancelled / the script stopped / time or
    /// steps run out?
    fn check(&self) -> Result<(), Abort> {
        if self.stopping() {
            return Err(Abort::Interrupt(Interrupt::Stopped));
        }
        let frames = self.frames.borrow();
        if let Some(f) = frames.last() {
            if f.token.load(Ordering::SeqCst) {
                return Err(Abort::Interrupt(Interrupt::Cancelled));
            }
            let now = Instant::now();
            if now > f.busy_deadline || now > f.hard_deadline {
                return Err(Abort::Interrupt(Interrupt::Timeout));
            }
            if self.limits.max_steps > 0 && self.steps.get().saturating_sub(f.steps_start) > self.limits.max_steps {
                return Err(Abort::Steps);
            }
        }
        Ok(())
    }

    /// `check()` for host functions that act on the outside world.
    fn check_lua(&self) -> mlua::Result<()> {
        self.check().map_err(abort)
    }

    /// The Luau interrupt: counts steps, and every `CHECK_EVERY` of them ends
    /// the callback if it was cancelled, the script is stopping, or it ran out
    /// of time, steps or stack. Keeps failing until the callback has unwound.
    fn interrupt(&self, lua: &Lua) -> mlua::Result<VmState> {
        let n = self.steps.get().wrapping_add(1);
        self.steps.set(n);
        if !n.is_multiple_of(CHECK_EVERY) {
            return Ok(VmState::Continue);
        }
        self.check_lua()?;
        let base = self.frames.borrow().last().map(|f| f.depth_base);
        if let Some(base) = base {
            if lua.inspect_stack(base + self.limits.max_call_depth, |_| ()).is_some() {
                return Err(runtime_err(format!(
                    "call depth over {} (endless recursion?)",
                    self.limits.max_call_depth
                )));
            }
        }
        Ok(VmState::Continue)
    }

    /// Run a host call whose time doesn't count against the busy limit.
    fn host_call<T>(&self, f: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let out = f();
        if let Some(fr) = self.frames.borrow_mut().last_mut() {
            fr.busy_deadline += start.elapsed();
        }
        out
    }

    /// A sanctioned, interruptible wait. Serves the inbox meanwhile (nested
    /// handlers / timers), so a newer debounce run can cancel this one.
    fn wait(&self, lua: &Lua, ms: u64) -> Result<(), Interrupt> {
        let start = Instant::now();
        let steps_before = self.steps.get();
        let end = start + Duration::from_millis(ms);
        let frame = self.frames.borrow().len().checked_sub(1);
        let hard = frame.map(|i| self.frames.borrow()[i].hard_deadline);
        let depth = self.depth.get() + 1;
        self.depth.set(depth);
        let result = loop {
            if let Err(i) = self.check_frame(frame) {
                break Err(i);
            }
            let now = Instant::now();
            if now >= end {
                break Ok(());
            }
            if hard.is_some_and(|h| now >= h) {
                break Err(Interrupt::Timeout);
            }
            if depth > self.limits.max_pump_depth {
                std::thread::sleep((end - now).min(Duration::from_millis(10)));
                continue;
            }
            // Timers that came due run first (then loop to re-check us).
            if self.timers.borrow().next_due().is_some_and(|d| d <= now) {
                self.run_due_timers(lua);
                continue;
            }
            let until = hard.map_or(end, |h| h.min(end));
            let next = self.timers.borrow().next_due().map_or(until, |d| d.min(until));
            match self.rx.recv_timeout(next.saturating_duration_since(now)) {
                Ok(Msg::Event(ev)) => self.dispatch(lua, ev),
                Ok(Msg::Control(c)) => self.control(lua, c),
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => self.set_stop(),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        self.depth.set(self.depth.get() - 1);
        self.credit(frame, start.elapsed(), self.steps.get().wrapping_sub(steps_before));
        result
    }

    /// The restore wait of `param_script`: serves the inbox like `wait`, but
    /// always lasts the full time (an interruption is reported afterwards), so
    /// the remembered values are always put back.
    fn wait_restore(&self, lua: &Lua, ms: u64) -> Result<(), Interrupt> {
        let start = Instant::now();
        let r = self.wait(lua, ms);
        let rest = Duration::from_millis(ms).saturating_sub(start.elapsed());
        if !rest.is_zero() {
            let frame = self.frames.borrow().len().checked_sub(1);
            std::thread::sleep(rest);
            self.credit(frame, rest, 0);
        }
        r
    }

    /// Time and steps spent waiting (and in handlers that ran meanwhile)
    /// don't count against the waiting callback.
    fn credit(&self, frame: Option<usize>, d: Duration, steps: u64) {
        if let Some(i) = frame {
            if let Some(f) = self.frames.borrow_mut().get_mut(i) {
                f.busy_deadline += d;
                f.steps_start += steps;
            }
        }
    }

    /// `check()` for a specific frame (the one a wait started in).
    fn check_frame(&self, frame: Option<usize>) -> Result<(), Interrupt> {
        if self.stopping() {
            return Err(Interrupt::Stopped);
        }
        if let Some(i) = frame {
            if let Some(f) = self.frames.borrow().get(i) {
                if f.token.load(Ordering::SeqCst) {
                    return Err(Interrupt::Cancelled);
                }
            }
        }
        Ok(())
    }

    // ---- dispatch -----------------------------------------------------------

    fn dispatch(&self, lua: &Lua, ev: Stamped) {
        if ev.at_ms < self.started_ms {
            return; // older than this script
        }
        let kind = ev.event.kind();
        let hs = self.handlers.borrow()[kind.index()].clone();
        if hs.is_empty() {
            return;
        }
        for h in hs {
            if self.stopping() {
                return;
            }
            // A fresh table per handler, so one handler can't change what the
            // next one sees.
            match ev.event.to_lua(lua) {
                Ok(arg) => self.invoke(lua, &h, Value::Table(arg), self.never.clone(), kind.name()),
                Err(e) => self.handle_error(lua, kind.name(), &e),
            }
        }
    }

    /// A button press or a live setting change from the Scripts tab.
    fn control(&self, lua: &Lua, c: Control) {
        let schema = self.schema.borrow().clone();
        let Some(schema) = schema else { return };
        match c {
            Control::Press(key) => {
                let f = self.callbacks.borrow().get(&key).cloned();
                match (schema.is_button(&key), f) {
                    (true, Some(f)) => {
                        self.info(format!("button {key:?} pressed"));
                        let cfg = self.cfg.borrow().clone();
                        self.invoke(lua, &f, cfg, self.never.clone(), &format!("button {key:?}"));
                    }
                    _ => self.warn(format!("no button {key:?}")),
                }
            }
            Control::Set { key, value } => {
                let Some(s) = schema.get(&key).filter(|s| s.live && !s.kind.is_button()) else {
                    self.warn(format!("setting {key:?} can't change while the script runs"));
                    return;
                };
                let value = match settings::validate(&s.kind, &value) {
                    Ok(v) => v,
                    Err(e) => {
                        self.warn(format!("setting {key}: {e}; ignored"));
                        return;
                    }
                };
                let cfg = self.cfg.borrow().clone();
                let Some(cfg) = cfg else { return };
                let swapped = (|| -> mlua::Result<(Value, Value)> {
                    let new = settings::json_to_lua(lua, &value)?;
                    let old: Value = cfg.raw_get(key.as_str())?;
                    cfg.set_readonly(false);
                    let r = cfg.raw_set(key.as_str(), new.clone());
                    cfg.set_readonly(true);
                    r.map(|()| (new, old))
                })();
                match swapped {
                    Ok((new, old)) => {
                        self.push_log("debug", format!("setting {key} = {value}"));
                        let f = self.callbacks.borrow().get(&key).cloned();
                        if let Some(f) = f {
                            self.invoke(lua, &f, (new, old, cfg), self.never.clone(), &format!("on_change {key:?}"));
                        }
                    }
                    Err(e) => self.handle_error(lua, &format!("setting {key}"), &e),
                }
            }
        }
    }

    /// Run due timers (bounded, so a fast `every` can't starve the inbox).
    fn run_due_timers(&self, lua: &Lua) {
        for _ in 0..16 {
            if self.stopping() {
                return;
            }
            let now = Instant::now();
            let picked = {
                let mut ts = self.timers.borrow_mut();
                let Some(pos) =
                    ts.list.iter().enumerate().filter(|(_, t)| t.due <= now).min_by_key(|(_, t)| t.due).map(|(i, _)| i)
                else {
                    return;
                };
                let t = ts.list.swap_remove(pos);
                let label = match &t.kind {
                    TimerKind::After => "after".to_string(),
                    TimerKind::Every(_) => "every".to_string(),
                    TimerKind::Debounce(k) => format!("debounce {k:?}"),
                };
                let key = match &t.kind {
                    TimerKind::Debounce(k) => Some(k.clone()),
                    _ => None,
                };
                if let Some(k) = &key {
                    if let Some(e) = ts.debounce.get_mut(k) {
                        e.0 = None; // now running
                    }
                }
                if let TimerKind::Every(iv) = t.kind {
                    let mut due = t.due + iv;
                    if due <= now {
                        due = now + iv;
                    }
                    ts.list.push(Timer { id: t.id, due, kind: TimerKind::Every(iv), f: t.f.clone(), token: t.token.clone() });
                }
                (t.f, t.token, label, key)
            };
            let (f, token, label, key) = picked;
            self.invoke(lua, &f, (), token.clone(), &label);
            if let Some(k) = key {
                let mut ts = self.timers.borrow_mut();
                if ts.debounce.get(&k).is_some_and(|(p, t)| p.is_none() && Arc::ptr_eq(t, &token)) {
                    ts.debounce.remove(&k);
                }
            }
        }
    }

    fn push_frame(&self, lua: &Lua, token: Token) {
        let now = Instant::now();
        let frame = Frame {
            token,
            busy_deadline: now + self.limits.busy_timeout,
            hard_deadline: now + self.limits.total_timeout,
            steps_start: self.steps.get(),
            depth_base: stack_depth(lua),
        };
        self.frames.borrow_mut().push(frame);
    }

    fn invoke(&self, lua: &Lua, f: &Function, args: impl IntoLuaMulti, token: Token, what: &str) {
        self.push_frame(lua, token);
        let r = f.call::<()>(args);
        self.frames.borrow_mut().pop();
        if let Err(e) = r {
            self.handle_error(lua, what, &e);
        }
    }

    fn handle_error(&self, lua: &Lua, what: &str, e: &mlua::Error) {
        if is_memory_error(e) {
            // The garbage it left behind would fail the next callback too.
            let _ = lua.gc_collect();
        }
        match find_abort(e) {
            Some(Abort::Interrupt(Interrupt::Cancelled)) => {
                self.push_log("debug", format!("{what}: cancelled by a newer run"));
                return;
            }
            Some(Abort::Interrupt(Interrupt::Stopped)) => return,
            _ => {}
        }
        let msg = describe(e, &self.limits);
        self.push_log("error", format!("{what}: {msg}"));
        let mut errs = self.errors.borrow_mut();
        let now = Instant::now();
        errs.push_back(now);
        while errs.front().is_some_and(|t| now.duration_since(*t) > self.limits.error_window) {
            errs.pop_front();
        }
        if errs.len() >= self.limits.error_limit {
            *self.tripped.borrow_mut() =
                Some(format!("{} errors within {} s; last: {what}: {msg}", errs.len(), self.limits.error_window.as_secs()));
            self.set_stop();
        }
    }

    // ---- registration (host fns) -------------------------------------------

    fn add_timer(&self, ms: i64, kind: TimerKind, f: Function, token: Token) -> mlua::Result<i64> {
        let ms = self.timer_ms(ms)?;
        let mut ts = self.timers.borrow_mut();
        // A newer debounce run replaces (cancels) the pending or running one.
        if let TimerKind::Debounce(key) = &kind {
            ts.cancel_key(key);
        }
        if ts.list.len() >= self.limits.max_timers {
            return Err(runtime_err(format!("too many timers (max {})", self.limits.max_timers)));
        }
        ts.next_id += 1;
        let id = ts.next_id;
        if let TimerKind::Debounce(key) = &kind {
            ts.debounce.insert(key.clone(), (Some(id), token.clone()));
        }
        ts.list.push(Timer { id, due: Instant::now() + Duration::from_millis(ms), kind, f, token });
        Ok(id)
    }

    fn timer_ms(&self, ms: i64) -> mlua::Result<u64> {
        if ms < 0 || ms as u64 > self.limits.max_timer_ms {
            return Err(runtime_err(format!("timer delay out of range: {ms} ms")));
        }
        Ok(ms as u64)
    }

    /// Let go of every Lua function this thread holds (before the state goes).
    fn release(&self) {
        self.handlers.borrow_mut().iter_mut().for_each(Vec::clear);
        self.callbacks.borrow_mut().clear();
        self.cfg.borrow_mut().take();
        let mut ts = self.timers.borrow_mut();
        ts.list.clear();
        ts.debounce.clear();
    }
}

/// How many stack levels are active on the running Lua thread.
fn stack_depth(lua: &Lua) -> usize {
    let mut d = 0;
    while lua.inspect_stack(d, |_| ()).is_some() {
        d += 1;
    }
    d
}

/// A readable message: Luau's own message (which names the file and line),
/// without the stack traceback.
fn describe(e: &mlua::Error, l: &Limits) -> String {
    if let Some(a) = find_abort(e) {
        return match a {
            Abort::Steps => format!(
                "used more than {} steps (function calls and loop iterations; endless loop?)",
                l.max_steps
            ),
            _ => format!(
                "took longer than {:.1} s of busy time (limit; waits not counted) or {} s in total",
                l.busy_timeout.as_secs_f32(),
                l.total_timeout.as_secs()
            ),
        };
    }
    match e {
        mlua::Error::MemoryError(_) => format!("out of memory (limit {} MiB per script)", l.max_memory / (1024 * 1024)),
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::RuntimeError(m) => strip_traceback(m).to_string(),
        mlua::Error::CallbackError { traceback, cause } => {
            let inner = describe(cause, l);
            // A host function failed: say where the script called it from.
            match script_location(traceback) {
                Some(loc) if !inner.starts_with(&loc) => format!("{loc}: {inner}"),
                _ => inner,
            }
        }
        mlua::Error::WithContext { cause, .. } => describe(cause, l),
        other => strip_traceback(&other.to_string()).to_string(),
    }
}

fn strip_traceback(s: &str) -> &str {
    s.split("\nstack traceback:").next().unwrap_or(s).trim_end()
}

/// `file.lua:12` from the first script frame of a traceback.
fn script_location(traceback: &str) -> Option<String> {
    traceback.lines().map(str::trim).filter(|l| !l.starts_with('[') && !l.starts_with("stack traceback")).find_map(|l| {
        let mut parts = l.splitn(3, ':');
        let file = parts.next()?;
        let line = parts.next()?;
        (!file.is_empty() && line.parse::<u32>().is_ok()).then(|| format!("{file}:{line}"))
    })
}

/// Validate an avatar parameter name: printable, no OSC pattern characters.
fn check_param_name(name: &str) -> mlua::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('/')
        && name.chars().all(|c| !c.is_control() && !c.is_whitespace() && !"#*,?[]{}".contains(c));
    if ok {
        Ok(())
    } else {
        Err(runtime_err(format!("invalid parameter name {name:?}")))
    }
}

/// A Lua value's type name, for error messages.
fn check_alert_key(key: &str) -> mlua::Result<()> {
    if key.is_empty() || key.chars().count() > MAX_ALERT_KEY_CHARS {
        return Err(runtime_err(format!("alert(): the key must be 1–{MAX_ALERT_KEY_CHARS} characters")));
    }
    Ok(())
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Integer(_) => "number",
        other => other.type_name(),
    }
}

/// Milliseconds from a Lua number (fractions are dropped).
fn ms_arg(v: &Value, what: &str) -> mlua::Result<i64> {
    match v {
        Value::Integer(i) => Ok(*i),
        Value::Number(n) if n.is_finite() => Ok(n.trunc() as i64),
        other => Err(runtime_err(format!("{what}: expected a number of milliseconds, got {}", type_name(other)))),
    }
}

/// `tostring()` of every argument, tab-separated (like Lua's `print`).
fn join_args(args: &[Value]) -> mlua::Result<String> {
    let parts: Vec<String> = args.iter().map(|v| v.to_string()).collect::<mlua::Result<_>>()?;
    Ok(parts.join("\t"))
}

struct Ops<'a> {
    sc: &'a Ctx,
    lua: &'a Lua,
}

impl ParamOps for Ops<'_> {
    fn lookup(&mut self, name: &str) -> Option<(ParamType, OscValue)> {
        if check_param_name(name).is_err() {
            return None;
        }
        self.sc.host_call(|| self.sc.host.param(name))
    }
    fn send(&mut self, name: &str, value: OscValue) {
        self.sc.host.send_param(name, value);
    }
    fn wait(&mut self, ms: u64) -> Result<(), Interrupt> {
        self.sc.wait(self.lua, ms)
    }
    fn wait_restore(&mut self, ms: u64) -> Result<(), Interrupt> {
        self.sc.wait_restore(self.lua, ms)
    }
    fn check(&mut self) -> Result<(), Interrupt> {
        match self.sc.check() {
            Err(Abort::Interrupt(i)) => Err(i),
            // A list sends at most MAX_LINES parameters; steps are about Lua.
            Err(Abort::Steps) | Ok(()) => Ok(()),
        }
    }
    fn log(&mut self, msg: String) {
        self.sc.push_log("debug", msg);
    }
}

fn run_param_script(sc: &Ctx, lua: &Lua, lines: &[String]) -> mlua::Result<i64> {
    sc.check_lua()?;
    let (parsed, bad) = param_script::parse_lines(lines);
    for b in &bad {
        sc.warn_bad_line(b);
    }
    let mut ops = Ops { sc, lua };
    param_script::execute(&parsed, &mut ops).map(|n| n as i64).map_err(|i| abort(Abort::Interrupt(i)))
}

// ---- the sandboxed state -------------------------------------------------------

/// The `pcall` family, rewrapped so an abort (cancelled run, stopped script,
/// time or step limit) is raised again instead of being returned to the
/// script. `xpcall`'s handler doesn't see it either.
const PCALL_WRAPPERS: &str = r#"
local rawpcall, rawxpcall, rawresume, isabort, checkabort, error, type = ...
local function pass(ok, ...)
    if not ok then
        if isabort((...)) then
            error((...), 0)
        end
        -- Aborted while xpcall's handler ran ("error in error handling"):
        -- raises the abort again.
        checkabort()
    end
    return ok, ...
end
local function pcall(f, ...)
    return pass(rawpcall(f, ...))
end
local function xpcall(f, handler, ...)
    if type(handler) ~= "function" then
        error("bad argument #2 to 'xpcall' (function expected)", 2)
    end
    return pass(rawxpcall(f, function(e)
        if isabort(e) then
            return e
        end
        return handler(e)
    end, ...))
end
local function resume(co, ...)
    return pass(rawresume(co, ...))
end
return pcall, xpcall, resume
"#;

/// Globals Luau or mlua provide that scripts must not have: module loading,
/// source/bytecode loading, and environment access.
const REMOVED_GLOBALS: [&str; 8] = ["require", "load", "loadstring", "loadfile", "dofile", "getfenv", "setfenv", "module"];

/// The Lua state for one script: safe libraries, the host API, sandboxed.
/// Returns the state and the script's environment table.
fn build_lua(sc: &Rc<Ctx>) -> mlua::Result<(Lua, Table)> {
    let lua = Lua::new_with(StdLib::ALL_SAFE, LuaOptions::default())?;
    let g = lua.globals();
    for name in REMOVED_GLOBALS {
        g.raw_remove(name)?;
    }

    // os: only the clock and dates.
    let os: Table = g.get("os")?;
    let safe_os = lua.create_table()?;
    for name in ["clock", "time", "date"] {
        safe_os.raw_set(name, os.get::<Value>(name)?)?;
    }
    g.raw_set("os", safe_os)?;

    // debug: `debug.traceback()` only; `debug(x)` logs at detail level.
    let traceback: Value = g.get::<Table>("debug")?.get("traceback")?;
    let dbg = lua.create_table()?;
    dbg.raw_set("traceback", traceback)?;
    let dbg_meta = lua.create_table()?;
    let s = sc.clone();
    dbg_meta.raw_set(
        "__call",
        lua.create_function(move |_, args: Variadic<Value>| {
            s.check_lua()?;
            s.push_log("debug", join_args(args.get(1..).unwrap_or(&[]))?);
            Ok(())
        })?,
    )?;
    dbg_meta.raw_set("__metatable", false)?;
    dbg_meta.set_readonly(true);
    dbg.set_metatable(Some(dbg_meta))?;
    g.raw_set("debug", dbg)?;

    // pcall / xpcall / coroutine.resume that can't keep an abort.
    let isabort = lua.create_function(|_, v: Value| {
        Ok(match &v {
            Value::Error(e) => find_abort(e).is_some(),
            _ => false,
        })
    })?;
    let s = sc.clone();
    let checkabort = lua.create_function(move |_, ()| s.check_lua())?;
    let co: Table = g.get("coroutine")?;
    let (pcall, xpcall, resume): (Function, Function, Function) = lua
        .load(PCALL_WRAPPERS)
        .set_name("=nemurixr")
        .set_mode(ChunkMode::Text)
        .call((g.get::<Function>("pcall")?, g.get::<Function>("xpcall")?, co.get::<Function>("resume")?, isabort, checkabort, g.get::<Function>("error")?, g.get::<Function>("type")?))?;
    g.raw_set("pcall", pcall)?;
    g.raw_set("xpcall", xpcall)?;
    co.raw_set("resume", resume)?;

    register_api(&lua, &g, sc)?;

    // Libraries, builtin metatables and these globals become read-only.
    lua.sandbox(true)?;

    // The script's own globals live in its environment; reads fall through to
    // the (read-only) shared globals. The metatable is locked, so the script
    // can't unhook it.
    let env = lua.create_table()?;
    let meta = lua.create_table()?;
    meta.raw_set("__index", g)?;
    meta.raw_set("__metatable", "locked")?;
    meta.set_readonly(true);
    env.set_metatable(Some(meta))?;
    env.raw_set("_G", env.clone())?;
    env.raw_set("state", lua.create_table()?)?;

    let s = sc.clone();
    lua.set_interrupt(move |lua| s.interrupt(lua));
    lua.set_memory_limit(sc.limits.max_memory)?;
    Ok((lua, env))
}

/// Register a host function as a global. Every call first checks the run
/// hasn't been aborted (cancelled, stopped, out of time or steps), so an
/// aborted run can't reach the outside world at all.
fn host_fn<A, R, F>(lua: &Lua, g: &Table, sc: &Rc<Ctx>, name: &str, f: F) -> mlua::Result<()>
where
    A: FromLuaMulti,
    R: IntoLuaMulti,
    F: Fn(&Lua, &Ctx, A) -> mlua::Result<R> + 'static,
{
    let s = sc.clone();
    g.raw_set(
        name,
        lua.create_function(move |lua, args: A| {
            s.check_lua()?;
            f(lua, &s, args)
        })?,
    )
}

fn register_api(lua: &Lua, g: &Table, sc: &Rc<Ctx>) -> mlua::Result<()> {
    // --- settings ---
    host_fn(lua, g, sc, "settings", |lua, s, decl: Value| {
        // Only the top level itself: not a handler or timer (those run in a
        // frame of their own, also when they run during a top-level wait).
        if !s.top_level.get() || s.frames.borrow().len() != 1 {
            return Err(runtime_err("settings() can only be called at the top level of the script"));
        }
        if s.settings_declared.get() {
            return Err(runtime_err("settings() can only be called once"));
        }
        let Value::Table(decl) = decl else {
            return Err(runtime_err(format!("settings(): expected a table of settings, got {}", type_name(&decl))));
        };
        let (schema, callbacks) = settings::parse_schema(&decl).map_err(|e| runtime_err(format!("settings(): {e}")))?;
        s.settings_declared.set(true);
        let stored = s.host.script_settings(&s.shared.name);
        let resolved = settings::resolve(&schema, stored.as_ref());
        for (key, why) in &resolved.warnings {
            s.warn(format!("setting {key}: {why}; using the default"));
        }
        let schema = Arc::new(schema);
        *s.shared.declared.lock().unwrap() = Some(Declared { schema: Some(schema.clone()), error: None });
        let cfg = settings::values_to_lua(lua, &resolved.values)?;
        *s.schema.borrow_mut() = Some(schema);
        *s.cfg.borrow_mut() = Some(cfg.clone());
        *s.callbacks.borrow_mut() = callbacks.into_iter().collect();
        Ok(cfg)
    })?;

    // --- logging ---
    host_fn(lua, g, sc, "log", |_, s, v: Value| {
        s.info(v.to_string()?);
        Ok(())
    })?;
    host_fn(lua, g, sc, "print", |_, s, args: Variadic<Value>| {
        s.info(join_args(&args)?);
        Ok(())
    })?;

    // --- events & timers ---
    host_fn(lua, g, sc, "on", |_, s, (event, f): (String, Function)| {
        let kind = EventKind::from_name(&event).ok_or_else(|| {
            let names: Vec<_> = EventKind::ALL.iter().map(|k| k.name()).collect();
            runtime_err(format!("unknown event {event:?} (one of: {})", names.join(", ")))
        })?;
        let mut hs = s.handlers.borrow_mut();
        if hs.iter().map(Vec::len).sum::<usize>() >= s.limits.max_handlers {
            return Err(runtime_err(format!("too many handlers (max {})", s.limits.max_handlers)));
        }
        hs[kind.index()].push(f);
        s.shared.subscribed.fetch_or(kind.bit(), Ordering::Relaxed);
        Ok(())
    })?;
    host_fn(lua, g, sc, "after", |_, s, (ms, f): (Value, Function)| {
        s.add_timer(ms_arg(&ms, "after()")?, TimerKind::After, f, s.never.clone())
    })?;
    host_fn(lua, g, sc, "every", |_, s, (ms, f): (Value, Function)| {
        let ms = ms_arg(&ms, "every()")?;
        if ms < s.limits.min_every_ms as i64 {
            return Err(runtime_err(format!("every(): interval must be at least {} ms", s.limits.min_every_ms)));
        }
        let iv = Duration::from_millis(s.timer_ms(ms)?);
        s.add_timer(ms, TimerKind::Every(iv), f, s.never.clone())
    })?;
    host_fn(lua, g, sc, "debounce", |_, s, (key, ms, f): (String, Value, Function)| {
        s.add_timer(ms_arg(&ms, "debounce()")?, TimerKind::Debounce(key), f, Arc::new(AtomicBool::new(false)))
    })?;
    host_fn(lua, g, sc, "cancel", |_, s, what: Value| match &what {
        Value::String(k) => Ok(s.timers.borrow_mut().cancel_key(&k.to_string_lossy())),
        Value::Integer(_) | Value::Number(_) => Ok(s.timers.borrow_mut().cancel_id(ms_arg(&what, "cancel()")?)),
        other => Err(runtime_err(format!("cancel(): expected a debounce key or a timer id, got {}", type_name(other)))),
    })?;

    // --- avatar parameters ---
    host_fn(lua, g, sc, "osc_send", |_, s, (name, value): (String, Value)| {
        check_param_name(&name)?;
        let known = s.host_call(|| s.host.param(&name));
        let (v, typed) = match known {
            Some((ty, _)) => (OscValue::coerce_lua(&value, ty), true),
            // Type unknown (not on this avatar / VRChat not reachable): send
            // the script's own boolean/number as-is.
            None => (OscValue::from_lua(&value), false),
        };
        let v = v.ok_or_else(|| runtime_err(format!("osc_send: can't send a {} value", type_name(&value))))?;
        s.host.send_param(&name, v);
        Ok(typed)
    })?;
    host_fn(lua, g, sc, "osc_get", |_, s, (name, default): (String, Value)| {
        check_param_name(&name)?;
        Ok(s.host_call(|| s.host.param(&name)).map(|(_, v)| v.to_lua()).unwrap_or(default))
    })?;
    host_fn(lua, g, sc, "param_script", |lua, s, lines: Value| {
        let lines: Vec<String> = match &lines {
            Value::Table(t) => t
                .clone()
                .sequence_values::<Value>()
                .map(|v| match v? {
                    Value::String(s) => Ok(s.to_string_lossy()),
                    other => Err(runtime_err(format!("param_script: lines must be strings, got {}", type_name(&other)))),
                })
                .collect::<mlua::Result<_>>()?,
            Value::String(text) => {
                text.to_string_lossy().lines().filter(|l| !l.trim().is_empty()).map(str::to_string).collect()
            }
            other => {
                return Err(runtime_err(format!(
                    "param_script: expected a table of lines or a string, got {}",
                    type_name(other)
                )))
            }
        };
        run_param_script(s, lua, &lines)
    })?;

    // --- VRChat / app ---
    host_fn(lua, g, sc, "chatbox", |_, s, text: String| Ok(s.host.chatbox(&text)))?;
    host_fn(lua, g, sc, "now", |_, s, ()| Ok(s.host.now_ms()))?;
    host_fn(lua, g, sc, "sleep_phase", |_, s, ()| Ok(s.host.sleep_phase()))?;
    host_fn(lua, g, sc, "me", |lua, s, ()| s.host_call(|| s.host.me()).to_lua(lua))?;
    host_fn(lua, g, sc, "players", |lua, s, ()| {
        let list = lua.create_table()?;
        for p in s.host.players() {
            list.raw_push(p.to_lua(lua)?)?;
        }
        Ok(list)
    })?;
    host_fn(lua, g, sc, "is_favorite", |_, s, (user_id, group): (Value, String)| {
        Ok(match &user_id {
            Value::String(id) => {
                let id = id.to_string_lossy();
                !id.is_empty() && s.host_call(|| s.host.is_favorite(&id, &group))
            }
            _ => false, // nil (no id) or anything else
        })
    })?;
    host_fn(lua, g, sc, "my_status", |lua, s, ()| s.host_call(|| s.host.my_status()).to_lua(lua))?;
    host_fn(lua, g, sc, "run_command", |_, s, name: String| match s.host.run_command(&name) {
        Ok(()) => {
            s.info(format!("run_command({name:?})"));
            Ok(true)
        }
        Err(why) => {
            s.warn(format!("run_command({name:?}): {why}"));
            Ok(false)
        }
    })?;

    // --- alerts ---
    host_fn(lua, g, sc, "alert", |_, s, (key, text): (String, Option<String>)| match text {
        Some(t) if !t.trim().is_empty() => s.raise_alert(key, &t),
        _ => {
            s.clear_alert(&key);
            Ok(())
        }
    })?;
    host_fn(lua, g, sc, "clear_alert", |_, s, key: String| {
        s.clear_alert(&key);
        Ok(())
    })?;
    Ok(())
}

// ---- runner ---------------------------------------------------------------------

/// A handle to one script's thread.
pub struct ScriptRunner {
    tx: SyncSender<Msg>,
    shared: Arc<Shared>,
    outcome: Arc<Mutex<Option<Outcome>>>,
    dropped: AtomicU32,
}

impl ScriptRunner {
    /// Compile and start `source` on a new thread. Compile errors are reported
    /// through `outcome()` like any other failure.
    pub fn start(name: &str, source: String, host: Arc<dyn ScriptHost>, limits: Limits, log: Arc<LogBuffer>) -> Self {
        Self::spawn(name, source, host, limits, log, false)
    }

    /// A dry run of the top level, to read the script's settings: no host
    /// access (sends, the chatbox and commands do nothing, lookups find
    /// nothing; only `settings` sees the stored values), its own throwaway
    /// log, a 1 s busy / 2 s total limit, and it ends right after the top
    /// level. `None` if it didn't finish in time.
    pub fn probe(name: &str, source: String, stored: Option<serde_json::Map<String, serde_json::Value>>) -> Option<Declared> {
        let limits = Limits { busy_timeout: Duration::from_secs(1), total_timeout: Duration::from_secs(2), ..Limits::default() };
        let r = Self::spawn(name, source, Arc::new(ProbeHost { stored }), limits, Arc::new(LogBuffer::new()), true);
        r.wait_outcome(Duration::from_secs(3))?;
        r.declared()
    }

    fn spawn(name: &str, source: String, host: Arc<dyn ScriptHost>, limits: Limits, log: Arc<LogBuffer>, probe: bool) -> Self {
        let (tx, rx) = sync_channel(limits.inbox);
        let shared = Arc::new(Shared {
            name: name.to_string(),
            log,
            stop: AtomicBool::new(false),
            subscribed: AtomicU32::new(0),
            declared: Mutex::new(None),
            alerts: Mutex::new(BTreeMap::new()),
        });
        let outcome = Arc::new(Mutex::new(None));
        let (sh, o) = (shared.clone(), outcome.clone());
        let spawned = std::thread::Builder::new()
            .name(format!("script:{name}"))
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                let ctx = Rc::new(Ctx {
                    shared: sh,
                    host,
                    limits,
                    started_ms: crate::wall_ms(),
                    rx,
                    handlers: RefCell::new(vec![Vec::new(); EventKind::ALL.len()]),
                    timers: RefCell::new(Timers::default()),
                    frames: RefCell::new(Vec::new()),
                    depth: Cell::new(0),
                    steps: Cell::new(0),
                    errors: RefCell::new(VecDeque::new()),
                    tripped: RefCell::new(None),
                    never: Arc::new(AtomicBool::new(false)),
                    bad_line_warns: RefCell::new(HashMap::new()),
                    top_level: Cell::new(false),
                    settings_declared: Cell::new(false),
                    schema: RefCell::new(None),
                    cfg: RefCell::new(None),
                    callbacks: RefCell::new(HashMap::new()),
                });
                let result = thread_main(&ctx, source, probe);
                *o.lock().unwrap() = Some(result);
            });
        if let Err(e) = spawned {
            *outcome.lock().unwrap() = Some(Outcome::Error { message: format!("couldn't start a thread: {e}"), disabled: false });
        }
        ScriptRunner { tx, shared, outcome, dropped: AtomicU32::new(0) }
    }

    /// Queue an event (dropped if the script isn't subscribed or is backed up).
    pub fn send(&self, ev: &Stamped) {
        if !self.shared.subscribed(ev.event.kind()) {
            return;
        }
        match self.tx.try_send(Msg::Event(ev.clone())) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                // Warn on the first drop and then every 1000th.
                if self.dropped.fetch_add(1, Ordering::Relaxed).is_multiple_of(1000) {
                    self.shared.log.push(&self.shared.name, "warn", "event queue full; dropping events (handlers too slow?)");
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn subscribed(&self, kind: EventKind) -> bool {
        self.shared.subscribed(kind)
    }

    /// Press a button / change a live setting (handled on the script's thread,
    /// after anything already queued). Err if the script can't take it.
    pub fn control(&self, c: Control) -> Result<(), String> {
        if self.outcome().is_some() || self.shared.stop.load(Ordering::SeqCst) {
            return Err("the script isn't running".into());
        }
        match self.tx.try_send(Msg::Control(c)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => Err("the script is busy; try again".into()),
            Err(TrySendError::Disconnected(_)) => Err("the script isn't running".into()),
        }
    }

    /// The settings the script declared — `Some` once `settings { … }` has
    /// run or the top level has finished (or failed).
    pub fn declared(&self) -> Option<Declared> {
        self.shared.declared.lock().unwrap().clone()
    }

    /// What the script has raised with `alert`; none once it is stopping or
    /// has stopped (nothing is left to clear them).
    pub fn alerts(&self) -> Vec<ScriptAlert> {
        if self.shared.stop.load(Ordering::SeqCst) || self.outcome().is_some() {
            return Vec::new();
        }
        self.shared.alerts.lock().unwrap().values().cloned().collect()
    }

    /// Ask the script to stop (returns at once; the thread winds down after
    /// the current operation, restoring any `#` parameters first).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(Msg::Stop);
    }

    /// `Some` once the thread has ended.
    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome.lock().unwrap().clone()
    }

    /// Wait for the thread to end (tests).
    pub fn wait_outcome(&self, timeout: Duration) -> Option<Outcome> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Some(o) = self.outcome() {
                return Some(o);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }
}

impl Drop for ScriptRunner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The host of a dry run: nothing gets out, nothing comes in except the
/// stored settings.
struct ProbeHost {
    stored: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ScriptHost for ProbeHost {
    fn sleep_phase(&self) -> String {
        "awake".into()
    }
    fn me(&self) -> crate::Me {
        crate::Me::default()
    }
    fn players(&self) -> Vec<crate::Player> {
        Vec::new()
    }
    fn param(&self, _: &str) -> Option<(ParamType, OscValue)> {
        None
    }
    fn send_param(&self, _: &str, _: OscValue) {}
    fn chatbox(&self, _: &str) -> bool {
        false
    }
    fn is_favorite(&self, _: &str, _: &str) -> bool {
        false
    }
    fn my_status(&self) -> crate::MyStatus {
        crate::MyStatus::default()
    }
    fn run_command(&self, _: &str) -> Result<(), String> {
        Err("not run in a dry run".into())
    }
    fn script_enabled(&self, _: &str) -> bool {
        false
    }
    fn disable_script(&self, _: &str) {}
    fn script_settings(&self, _: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.stored.clone()
    }
}

fn thread_main(sc: &Rc<Ctx>, source: String, probe: bool) -> Outcome {
    let (lua, env) = match build_lua(sc) {
        Ok(x) => x,
        Err(e) => {
            let message = format!("couldn't set up the script: {e}");
            sc.push_log("error", message.clone());
            sc.top_level_done(Some(&message));
            return Outcome::Error { message, disabled: false };
        }
    };
    let outcome = run(sc, &lua, env, source, probe);
    // Let go of closures (and anything they captured) before the state.
    sc.release();
    drop(lua);
    outcome
}

impl Ctx {
    /// Record what the top level declared once it has finished (or failed).
    fn top_level_done(&self, error: Option<&str>) {
        let mut d = self.shared.declared.lock().unwrap();
        let d = d.get_or_insert_with(Declared::default);
        d.error = error.map(str::to_string);
    }
}

/// `probe`: a dry run that only runs the top level (to read the settings).
fn run(sc: &Ctx, lua: &Lua, env: Table, source: String, probe: bool) -> Outcome {
    // Text only: a precompiled (bytecode) chunk is never loaded.
    let chunk = lua
        .load(source.as_str())
        .set_name(format!("={}", sc.shared.name))
        .set_mode(ChunkMode::Text)
        .set_environment(env)
        .into_function();
    let main = match chunk {
        Ok(f) => f,
        Err(e) => {
            let message = format!("compile error: {}", describe(&e, &sc.limits));
            sc.push_log("error", message.clone());
            sc.top_level_done(Some(&message));
            return Outcome::Error { message, disabled: false };
        }
    };
    drop(source);

    // Top level: registers handlers, sets up state.
    sc.push_frame(lua, sc.never.clone());
    sc.top_level.set(true);
    let r = main.call::<()>(());
    sc.top_level.set(false);
    sc.frames.borrow_mut().pop();
    drop(main);
    if let Err(e) = r {
        if find_abort(&e) == Some(Abort::Interrupt(Interrupt::Stopped)) {
            return Outcome::Stopped;
        }
        let message = format!("startup failed: {}", describe(&e, &sc.limits));
        sc.push_log("error", message.clone());
        sc.top_level_done(Some(&message));
        return Outcome::Error { message, disabled: false };
    }
    sc.top_level_done(None);
    if probe {
        return Outcome::Stopped;
    }
    sc.info("started");

    while !sc.stopping() {
        sc.run_due_timers(lua);
        if sc.stopping() {
            break;
        }
        let now = Instant::now();
        let wait = sc
            .timers
            .borrow()
            .next_due()
            .map_or(Duration::from_millis(500), |d| d.saturating_duration_since(now).min(Duration::from_millis(500)));
        match sc.rx.recv_timeout(wait) {
            Ok(Msg::Event(ev)) => sc.dispatch(lua, ev),
            Ok(Msg::Control(c)) => sc.control(lua, c),
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    if let Some(why) = sc.tripped.borrow_mut().take() {
        let message = format!("stopped and disabled: {why}");
        sc.push_log("error", message.clone());
        return Outcome::Error { message, disabled: true };
    }
    sc.info("stopped");
    Outcome::Stopped
}
