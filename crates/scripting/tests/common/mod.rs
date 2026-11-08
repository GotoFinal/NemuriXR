// A scriptable fake host for the runtime and ported-script tests.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nemurixr_scripting::{
    Event, Limits, LogBuffer, Me, MyStatus, OscValue, Outcome, ParamType, Player, ScriptHost, ScriptRunner, Stamped,
};

#[derive(Default)]
pub struct MockHost {
    /// Added to the real clock for `now()` (to step past grace periods).
    pub clock_offset: AtomicI64,
    pub phase: Mutex<String>,
    pub me: Mutex<Me>,
    pub players: Mutex<Vec<Player>>,
    pub params: Mutex<HashMap<String, (ParamType, OscValue)>>,
    pub sent: Mutex<Vec<(Instant, String, OscValue)>>,
    pub chat: Mutex<Vec<String>>,
    /// group → user ids ("friend" = all groups)
    pub favorites: Mutex<HashMap<String, HashSet<String>>>,
    pub status: Mutex<MyStatus>,
    pub commands: Mutex<Vec<String>>,
    pub allowed_commands: Mutex<HashSet<String>>,
    pub enabled: Mutex<HashMap<String, bool>>,
    pub disabled: Mutex<Vec<String>>,
    /// file → stored settings (`scripting.settings[file]`).
    pub settings: Mutex<HashMap<String, serde_json::Map<String, serde_json::Value>>>,
}

impl MockHost {
    pub fn new() -> Arc<Self> {
        let h = MockHost::default();
        *h.phase.lock().unwrap() = "awake".into();
        *h.me.lock().unwrap() = Me { id: "usr_me".into(), name: "Me".into(), signed_in: true };
        Arc::new(h)
    }

    pub fn set_param(&self, name: &str, v: OscValue) {
        self.params.lock().unwrap().insert(name.into(), (v.param_type(), v));
    }

    pub fn advance(&self, ms: i64) {
        self.clock_offset.fetch_add(ms, Ordering::SeqCst);
    }

    /// "name=value" for every send so far.
    pub fn sends(&self) -> Vec<String> {
        self.sent.lock().unwrap().iter().map(|(_, n, v)| format!("{n}={v}")).collect()
    }

    pub fn clear_sends(&self) {
        self.sent.lock().unwrap().clear();
    }

    /// Store settings for `file` (a JSON object).
    pub fn set_settings(&self, file: &str, values: serde_json::Value) {
        let serde_json::Value::Object(m) = values else { panic!("settings must be an object") };
        self.settings.lock().unwrap().insert(file.into(), m);
    }

    pub fn add_favorite(&self, user: &str) {
        self.favorites.lock().unwrap().entry("friend".into()).or_default().insert(user.into());
    }
}

impl ScriptHost for MockHost {
    fn now_ms(&self) -> i64 {
        nemurixr_scripting::wall_ms() + self.clock_offset.load(Ordering::SeqCst)
    }
    fn sleep_phase(&self) -> String {
        self.phase.lock().unwrap().clone()
    }
    fn me(&self) -> Me {
        self.me.lock().unwrap().clone()
    }
    fn players(&self) -> Vec<Player> {
        self.players.lock().unwrap().clone()
    }
    fn param(&self, name: &str) -> Option<(ParamType, OscValue)> {
        self.params.lock().unwrap().get(name).copied()
    }
    fn send_param(&self, name: &str, value: OscValue) {
        if let Some(p) = self.params.lock().unwrap().get_mut(name) {
            p.1 = value.convert(p.0);
        }
        self.sent.lock().unwrap().push((Instant::now(), name.to_string(), value));
    }
    fn chatbox(&self, text: &str) -> bool {
        self.chat.lock().unwrap().push(text.to_string());
        true
    }
    fn is_favorite(&self, user_id: &str, group: &str) -> bool {
        self.favorites.lock().unwrap().get(group).is_some_and(|s| s.contains(user_id))
    }
    fn my_status(&self) -> MyStatus {
        self.status.lock().unwrap().clone()
    }
    fn run_command(&self, name: &str) -> Result<(), String> {
        if self.allowed_commands.lock().unwrap().contains(name) {
            self.commands.lock().unwrap().push(name.to_string());
            Ok(())
        } else {
            Err("no such command".into())
        }
    }
    fn script_enabled(&self, file: &str) -> bool {
        self.enabled.lock().unwrap().get(file).copied().unwrap_or(false)
    }
    fn disable_script(&self, file: &str) {
        self.enabled.lock().unwrap().insert(file.into(), false);
        self.disabled.lock().unwrap().push(file.into());
    }
    fn script_settings(&self, file: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.settings.lock().unwrap().get(file).cloned()
    }
}

pub struct Harness {
    pub host: Arc<MockHost>,
    pub log: Arc<LogBuffer>,
    pub runner: ScriptRunner,
    pub name: String,
}

impl Harness {
    /// Start `src` and wait for its top level to finish.
    pub fn start(src: &str) -> Harness {
        Self::start_with(src, MockHost::new(), Limits::default())
    }

    pub fn start_with(src: &str, host: Arc<MockHost>, limits: Limits) -> Harness {
        Self::start_named("test.lua", src, host, limits)
    }

    /// Start `src` as script file `name` (whose stored settings it gets).
    pub fn start_named(name: &str, src: &str, host: Arc<MockHost>, limits: Limits) -> Harness {
        let log = Arc::new(LogBuffer::new());
        let name = name.to_string();
        let runner = ScriptRunner::start(&name, src.to_string(), host.clone(), limits, log.clone());
        let h = Harness { host, log, runner, name };
        let ok = wait_for(Duration::from_secs(5), || h.logs().iter().any(|l| l == "started") || h.runner.outcome().is_some());
        assert!(ok, "script never started");
        h
    }

    pub fn emit(&self, e: Event) {
        self.runner.send(&Stamped { at_ms: nemurixr_scripting::wall_ms(), event: e });
    }

    pub fn logs(&self) -> Vec<String> {
        self.log.lines_for(&self.name)
    }

    pub fn has_log(&self, needle: &str) -> bool {
        self.logs().iter().any(|l| l.contains(needle))
    }

    pub fn wait_log(&self, needle: &str) -> bool {
        wait_for(Duration::from_secs(5), || self.has_log(needle))
    }

    pub fn errors(&self) -> Vec<String> {
        self.log.since(0).into_iter().filter(|l| l.level == "error").map(|l| l.text).collect()
    }

    pub fn outcome(&self) -> Option<Outcome> {
        self.runner.wait_outcome(Duration::from_secs(5))
    }

    /// Wait until no new log line has appeared for `quiet`.
    pub fn settle(&self, quiet: Duration) {
        let end = Instant::now() + Duration::from_secs(10);
        let mut last = self.log.since(0).len();
        let mut since = Instant::now();
        while Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
            let n = self.log.since(0).len();
            if n != last {
                last = n;
                since = Instant::now();
            } else if since.elapsed() >= quiet {
                return;
            }
        }
    }
}

pub fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    f()
}

pub fn player(name: &str, id: Option<&str>, local: bool) -> Player {
    Player { name: name.into(), user_id: id.map(str::to_string), is_local: local }
}

pub fn joined(name: &str, id: &str) -> Event {
    Event::PlayerJoined(player(name, Some(id), false))
}

pub fn left(name: &str, id: &str) -> Event {
    Event::PlayerLeft(player(name, Some(id), false))
}
