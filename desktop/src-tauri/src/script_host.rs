// Glue between the engine and the sandboxed event scripts
// (`nemurixr-scripting`): the `ScriptHost` the scripts call into, the global
// event entry point other modules use (`emit`, `set_roster`), the supervisor
// that keeps scripts and OSC input in step with the config, and the Tauri
// commands behind the Scripts tab.
//
// Locking: the script manager calls `script_enabled`/`disable_script` while it
// holds its own lock, and `set_phase` emits events while holding the engine
// lock — so the host keeps its own copy of the scripting config (updated by
// the commands here) instead of locking the engine from those two calls.
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use rosc::{OscMessage, OscPacket, OscType};
use serde::Serialize;

use nemurixr_core::scripting::{NamedCommand, OscInputConfig, ScriptingConfig};
use nemurixr_core::{SleepPhase, SleepTrigger};
use nemurixr_scripting::catalog::{ParamCatalog, Suggestion};
use nemurixr_scripting::chatbox::{self, Decision, Limiter};
use nemurixr_scripting::settings::{self, Check, Declared, View};
use nemurixr_scripting::{
    Control, Event, EventKind, Limits, LogLine, Me, MyStatus, OscValue, ParamType, Player, ScriptAlert, ScriptHost,
    ScriptInfo, ScriptManager,
};

use crate::osc_input::{OscInput, OscInputStatus};
use crate::script_vrchat::{Favorites, StatusCache};
use crate::vrchat_api::SharedApi;
use crate::Engine;

type Shared = Arc<Mutex<Engine>>;

static MANAGER: OnceLock<Arc<ScriptManager>> = OnceLock::new();
static ROSTER: Mutex<Roster> = Mutex::new(Roster { players: Vec::new(), local_id: None, local_name: None });

/// The VRChat log watcher's view of the instance.
struct Roster {
    players: Vec<Player>,
    local_id: Option<String>,
    local_name: Option<String>,
}

/// Hand an event to the running scripts (no-op before startup / without scripts).
pub fn emit(event: Event) {
    if let Some(m) = MANAGER.get() {
        m.emit(event);
    }
}

/// A sleep phase change, from `Engine::set_phase`.
pub fn emit_phase(old: SleepPhase, new: SleepPhase, trigger: SleepTrigger) {
    emit(Event::SleepPhase { old: phase_str(old).into(), new: phase_str(new).into(), trigger: trigger_str(trigger).into() });
}

/// The instance roster + local user, from the VRChat log watcher.
pub fn set_roster(players: Vec<Player>, local_id: Option<String>, local_name: Option<String>) {
    let mut r = ROSTER.lock().unwrap();
    r.players = players;
    r.local_id = local_id;
    r.local_name = local_name;
}

fn phase_str(p: SleepPhase) -> &'static str {
    match p {
        SleepPhase::Awake => "awake",
        SleepPhase::Prepare => "prepare",
        SleepPhase::Sleep => "sleep",
    }
}

fn trigger_str(t: SleepTrigger) -> &'static str {
    match t {
        SleepTrigger::Manual => "manual",
        SleepTrigger::Schedule => "schedule",
        SleepTrigger::Detection => "detection",
    }
}

/// `<XDG state>/nemurixr/params.json`: every avatar parameter seen.
fn catalog_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}/.local/state", std::env::var("HOME").unwrap_or_default()));
    PathBuf::from(base).join("nemurixr").join("params.json")
}

/// `<XDG config>/nemurixr/scripts`, next to config.json.
pub fn scripts_dir() -> PathBuf {
    let cfg = nemurixr_core::config::config_path();
    PathBuf::from(cfg).parent().map(|p| p.join("scripts")).unwrap_or_else(|| PathBuf::from("scripts"))
}

/// What a script can reach. See `ScriptHost` for the contract.
pub struct AppHost {
    engine: Shared,
    api: SharedApi,
    osc_in: Arc<OscInput>,
    cfg: RwLock<ScriptingConfig>,
    /// Scripts the manager asked to switch off (persisted by the supervisor).
    pending_disable: Mutex<Vec<String>>,
    send_sock: Option<UdpSocket>,
    chat: Arc<Mutex<ChatState>>,
    favorites: Mutex<Favorites>,
    status: Mutex<StatusCache>,
    signed_in: Mutex<bool>,
    command_last: Mutex<HashMap<String, Instant>>,
}

#[derive(Default)]
struct ChatState {
    limiter: Limiter,
    pending: Option<String>,
    scheduled: bool,
}

/// One command per name at most this often.
const COMMAND_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// A script restarts this long after its settings were last saved.
const SETTINGS_RELOAD_DEBOUNCE: Duration = Duration::from_millis(400);

impl AppHost {
    fn osc_target(&self) -> Option<SocketAddr> {
        let g = self.engine.lock().unwrap();
        crate::osc::resolve_target(&g.config.osc, g.osc_target)
    }

    fn send_osc(&self, addr: &str, args: Vec<OscType>) {
        let (Some(sock), Some(target)) = (self.send_sock.as_ref(), self.osc_target()) else {
            log::debug!("scripts: no OSC target; {addr} not sent");
            return;
        };
        let packet = OscPacket::Message(OscMessage { addr: addr.to_string(), args });
        match rosc::encoder::encode(&packet) {
            Ok(buf) => {
                if let Err(e) = sock.send_to(&buf, target) {
                    log::warn!("scripts: OSC send {addr} -> {target}: {e}");
                }
            }
            Err(e) => log::warn!("scripts: OSC encode {addr}: {e}"),
        }
    }

    fn signed_in(&self) -> bool {
        // Don't wait behind a slow API call holding the lock.
        match self.api.try_lock() {
            Ok(a) => {
                let v = a.user_id.is_some();
                *self.signed_in.lock().unwrap() = v;
                v
            }
            Err(_) => *self.signed_in.lock().unwrap(),
        }
    }

    fn set_cfg(&self, f: impl FnOnce(&mut ScriptingConfig)) {
        let snapshot = {
            let mut c = self.cfg.write().unwrap();
            f(&mut c);
            c.clone()
        };
        let mut g = self.engine.lock().unwrap();
        g.config.scripting = snapshot;
        g.config.save();
    }

    fn chat_send(&self, text: &str) {
        self.send_osc("/chatbox/input", vec![OscType::String(text.to_string()), OscType::Bool(true), OscType::Bool(false)]);
    }
}

impl ScriptHost for AppHost {
    fn sleep_phase(&self) -> String {
        phase_str(self.engine.lock().unwrap().state.sleep_phase).to_string()
    }

    fn me(&self) -> Me {
        let (rid, rname) = {
            let r = ROSTER.lock().unwrap();
            (r.local_id.clone(), r.local_name.clone())
        };
        let signed_in = self.signed_in();
        let (aid, aname) = match self.api.try_lock() {
            Ok(a) => (a.user_id.clone(), a.username.clone()),
            Err(_) => (None, None),
        };
        Me { id: rid.or(aid).unwrap_or_default(), name: rname.or(aname).unwrap_or_default(), signed_in }
    }

    fn players(&self) -> Vec<Player> {
        ROSTER.lock().unwrap().players.clone()
    }

    fn param(&self, name: &str) -> Option<(ParamType, OscValue)> {
        self.osc_in.lookup(name)
    }

    fn send_param(&self, name: &str, value: OscValue) {
        let arg = match value {
            OscValue::Bool(b) => OscType::Bool(b),
            OscValue::Int(i) => OscType::Int(i),
            OscValue::Float(f) => OscType::Float(f),
        };
        self.send_osc(&format!("{}{name}", nemurixr_scripting::oscquery::PARAMS_PREFIX), vec![arg]);
        // VRChat doesn't echo what it receives; remember what we set.
        self.osc_in.params.observe(name, value);
        let ty = self.osc_in.params.get(name).map_or(value.param_type(), |(t, _)| t);
        self.osc_in.catalog.seen(name, ty, nemurixr_scripting::wall_ms());
    }

    fn chatbox(&self, text: &str) -> bool {
        let text = chatbox::clamp_text(text);
        let mut st = self.chat.lock().unwrap();
        match st.limiter.decide(Instant::now()) {
            Decision::Now => {
                st.pending = None;
                drop(st);
                self.chat_send(&text);
            }
            Decision::At(when) => {
                st.pending = Some(text); // a newer message replaces a held one
                if !st.scheduled {
                    st.scheduled = true;
                    let chat = self.chat.clone();
                    let sock = self.send_sock.as_ref().and_then(|s| s.try_clone().ok());
                    let target = self.osc_target();
                    std::thread::spawn(move || {
                        std::thread::sleep(when.saturating_duration_since(Instant::now()));
                        let text = {
                            let mut st = chat.lock().unwrap();
                            st.scheduled = false;
                            st.limiter.sent(Instant::now());
                            st.pending.take()
                        };
                        if let (Some(text), Some(sock), Some(target)) = (text, sock, target) {
                            let p = OscPacket::Message(OscMessage {
                                addr: "/chatbox/input".into(),
                                args: vec![OscType::String(text), OscType::Bool(true), OscType::Bool(false)],
                            });
                            if let Ok(buf) = rosc::encoder::encode(&p) {
                                let _ = sock.send_to(&buf, target);
                            }
                        }
                    });
                }
            }
        }
        true
    }

    fn is_favorite(&self, user_id: &str, group: &str) -> bool {
        if !user_id.starts_with("usr_") {
            return false;
        }
        let mut f = self.favorites.lock().unwrap();
        f.ensure_fresh(&self.api);
        f.contains(user_id, group)
    }

    fn my_status(&self) -> MyStatus {
        self.status.lock().unwrap().get(&self.api)
    }

    fn run_command(&self, name: &str) -> Result<(), String> {
        let cmd = {
            let c = self.cfg.read().unwrap();
            c.command(name).map(str::to_string)
        };
        let Some(cmd) = cmd else {
            return Err("no command with that name (add it under Scripts → Commands)".into());
        };
        {
            let mut last = self.command_last.lock().unwrap();
            let now = Instant::now();
            if last.get(name).is_some_and(|t| now.duration_since(*t) < COMMAND_MIN_INTERVAL) {
                return Err("ran less than a second ago; skipped".into());
            }
            last.insert(name.to_string(), now);
        }
        std::thread::spawn(move || match std::process::Command::new("sh").arg("-c").arg(&cmd).spawn() {
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(e) => log::warn!("script command failed to start: {e}"),
        });
        Ok(())
    }

    fn script_enabled(&self, file: &str) -> bool {
        self.cfg.read().unwrap().script_enabled(file)
    }

    fn disable_script(&self, file: &str) {
        self.cfg.write().unwrap().scripts.insert(file.to_string(), false);
        self.pending_disable.lock().unwrap().push(file.to_string());
    }

    fn script_settings(&self, file: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.cfg.read().unwrap().settings.get(file).cloned()
    }
}

/// Managed by Tauri for the Scripts tab.
pub struct Scripts {
    pub manager: Arc<ScriptManager>,
    host: Arc<AppHost>,
    osc_in: Arc<OscInput>,
}

impl Scripts {
    /// On quit: stop scripts (waiting briefly so held `#` parameters are
    /// restored), then the OSC input / OSCQuery advertisement.
    pub fn stop_all(&self) {
        self.manager.shutdown(Duration::from_millis(500));
        self.osc_in.stop();
        self.osc_in.catalog.save(Duration::ZERO);
    }
}

/// Create the manager (and the empty scripts folder), and start the
/// supervisor (rescans once a second; OSC input runs while any script does).
pub fn spawn(engine: Shared, api: SharedApi) -> Scripts {
    let cfg = engine.lock().unwrap().config.scripting.clone();
    let osc_in = OscInput::new(Arc::new(emit), Arc::new(ParamCatalog::load(catalog_path())));
    let host = Arc::new(AppHost {
        engine: engine.clone(),
        api,
        osc_in: osc_in.clone(),
        cfg: RwLock::new(cfg),
        pending_disable: Mutex::new(Vec::new()),
        send_sock: UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok(),
        chat: Arc::new(Mutex::new(ChatState::default())),
        favorites: Mutex::new(Favorites::default()),
        status: Mutex::new(StatusCache::default()),
        signed_in: Mutex::new(false),
        command_last: Mutex::new(HashMap::new()),
    });
    let manager = ScriptManager::new(scripts_dir(), host.clone(), Limits::default());
    manager.ensure_dir();
    let _ = MANAGER.set(manager.clone());

    let (m, h, o) = (manager.clone(), host.clone(), osc_in.clone());
    std::thread::Builder::new()
        .name("scripts".into())
        .spawn(move || loop {
            m.tick();
            let disabled: Vec<String> = std::mem::take(&mut *h.pending_disable.lock().unwrap());
            if !disabled.is_empty() {
                h.set_cfg(|_| {}); // the cache already has them off; persist
            }
            if m.any_running(None) {
                let cfg = h.cfg.read().unwrap().osc_input.clone();
                o.ensure_started(&cfg);
                o.want_osc_events.store(m.any_running(Some(EventKind::Osc)), Ordering::Relaxed);
            } else {
                o.stop();
            }
            o.catalog.save(Duration::from_secs(30));
            // Once a second, or sooner for a debounced settings reload.
            let wait = m.next_reload().map_or(Duration::from_secs(1), |t| {
                t.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(20), Duration::from_secs(1))
            });
            std::thread::sleep(wait);
        })
        .ok();
    Scripts { manager, host, osc_in }
}

/// The incoming config's scripting section is ignored: scripts are switched
/// through the commands below, and the frontend's copy may be stale.
pub fn keep_scripting(engine_cfg: &nemurixr_core::Config, incoming: &mut nemurixr_core::Config) {
    incoming.scripting = engine_cfg.scripting.clone();
}

// ---- Tauri commands -------------------------------------------------------------

#[derive(Serialize)]
pub struct ScriptsOverview {
    dir: String,
    enabled: bool,
    scripts: Vec<ScriptInfo>,
    commands: Vec<NamedCommand>,
    osc_input: OscInputConfig,
    osc_status: OscInputStatus,
    signed_in: bool,
}

fn check_name(file: &str) -> Result<(), String> {
    if nemurixr_scripting::valid_script_name(file) {
        Ok(())
    } else {
        Err("Script names use letters, digits, - _ . and end in .lua (or .luau)".into())
    }
}

#[tauri::command]
pub fn scripts_overview(s: tauri::State<Scripts>) -> ScriptsOverview {
    let cfg = s.host.cfg.read().unwrap().clone();
    ScriptsOverview {
        dir: s.manager.dir().display().to_string(),
        enabled: cfg.enabled,
        scripts: s.manager.list(),
        commands: cfg.commands,
        osc_input: cfg.osc_input,
        osc_status: s.osc_in.status(),
        signed_in: s.host.signed_in(),
    }
}

/// For the banner on every tab (polled with the state).
#[tauri::command]
pub fn scripts_alerts(s: tauri::State<Scripts>) -> Vec<ScriptAlert> {
    s.manager.alerts()
}

#[tauri::command]
pub fn scripts_set_enabled(s: tauri::State<Scripts>, file: String, enabled: bool) -> Result<(), String> {
    check_name(&file)?;
    s.host.set_cfg(|c| {
        c.scripts.insert(file, enabled);
    });
    s.manager.tick();
    Ok(())
}

#[tauri::command]
pub fn scripts_set_master(s: tauri::State<Scripts>, enabled: bool) {
    s.host.set_cfg(|c| c.enabled = enabled);
    s.manager.tick();
}

#[tauri::command]
pub fn scripts_set_commands(s: tauri::State<Scripts>, commands: Vec<NamedCommand>) -> Vec<NamedCommand> {
    let clean = ScriptingConfig::sanitize_commands(commands);
    let out = clean.clone();
    s.host.set_cfg(|c| c.commands = clean);
    out
}

/// The OSC tab's "Receiving from VRChat" card.
#[derive(Serialize)]
pub struct OscInputOverview {
    osc_input: OscInputConfig,
    osc_status: OscInputStatus,
    /// Avatar parameters remembered for suggestions.
    known_params: usize,
}

#[tauri::command]
pub fn osc_input_overview(s: tauri::State<Scripts>) -> OscInputOverview {
    OscInputOverview {
        osc_input: s.host.cfg.read().unwrap().osc_input.clone(),
        osc_status: s.osc_in.status(),
        known_params: s.osc_in.catalog.len(),
    }
}

#[tauri::command]
pub fn scripts_set_osc_input(s: tauri::State<Scripts>, osc_input: OscInputConfig) {
    s.host.set_cfg(|c| c.osc_input = osc_input);
}

#[tauri::command]
pub fn scripts_reload(s: tauri::State<Scripts>, file: Option<String>) -> Result<(), String> {
    if let Some(f) = &file {
        check_name(f)?;
    }
    s.manager.reload(file.as_deref());
    Ok(())
}

#[tauri::command]
pub fn scripts_log(s: tauri::State<Scripts>, since: u64) -> Vec<LogLine> {
    s.manager.log().since(since)
}

#[tauri::command]
pub fn scripts_open_folder(s: tauri::State<Scripts>) -> Result<(), String> {
    let dir = s.manager.dir().to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    tauri_plugin_opener::open_path(dir, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn scripts_read(s: tauri::State<Scripts>, file: String) -> Result<String, String> {
    check_name(&file)?;
    let path = s.manager.dir().join(&file);
    let md = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !md.is_file() || md.len() > nemurixr_scripting::MAX_SCRIPT_BYTES {
        return Err("Not a script file (or too large)".into());
    }
    std::fs::read_to_string(path).map_err(|e| e.to_string())
}

/// Save a script (creating it if new — new scripts start disabled). Written
/// to a temp file and renamed, so a running script never reads half a file.
#[tauri::command]
pub fn scripts_write(s: tauri::State<Scripts>, file: String, text: String) -> Result<(), String> {
    check_name(&file)?;
    if text.len() as u64 > nemurixr_scripting::MAX_SCRIPT_BYTES {
        return Err("Script is too large".into());
    }
    let dir = s.manager.dir();
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(&file);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err("Not a regular file".into());
    }
    let tmp = dir.join(format!(".{file}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    s.manager.tick();
    Ok(())
}

// ---- per-script settings ----------------------------------------------------------
//
// Desktop-only like the rest of `scripting`: the overlay's IPC `SetConfig`
// goes through `merge_overlay_changes`, which never copies the scripting
// section, and `set_config` keeps the engine's copy (`keep_scripting`).

/// What `file` declares (may run a dry run of its top level: off the async
/// runtime's threads).
async fn declared(s: &Scripts, file: &str) -> Result<Declared, String> {
    check_name(file)?;
    let (m, f) = (s.manager.clone(), file.to_string());
    tauri::async_runtime::spawn_blocking(move || m.settings(&f)).await.map_err(|e| e.to_string())?
}

fn settings_view(s: &Scripts, file: &str, d: &Declared) -> View {
    let cfg = s.host.cfg.read().unwrap();
    View::build(file, d, cfg.settings.get(file))
}

/// The Settings panel of one script: schema, stored and effective values,
/// warnings.
#[tauri::command]
pub async fn scripts_settings(s: tauri::State<'_, Scripts>, file: String) -> Result<View, String> {
    let d = declared(&s, &file).await?;
    Ok(settings_view(&s, &file, &d))
}

/// Check edits (key → value, `null` = default) without saving.
#[tauri::command]
pub async fn scripts_check_settings(
    s: tauri::State<'_, Scripts>,
    file: String,
    values: serde_json::Map<String, serde_json::Value>,
) -> Result<Check, String> {
    let d = declared(&s, &file).await?;
    let schema = d.schema.ok_or("This script declares no settings")?;
    let cfg = s.host.cfg.read().unwrap();
    Ok(settings::apply_update(&schema, cfg.settings.get(&file), &values).1)
}

/// Save edits (key → value, `null` = back to the default; other stored keys
/// are kept). If only live settings (`on_change` / `live = true`) changed, the
/// running script gets the new values in place; otherwise it reloads, debounced.
#[tauri::command]
pub async fn scripts_set_settings(
    s: tauri::State<'_, Scripts>,
    file: String,
    values: serde_json::Map<String, serde_json::Value>,
) -> Result<View, String> {
    let d = declared(&s, &file).await?;
    let schema = d.schema.clone().ok_or("This script's settings aren't known (it declares none, or failed before declaring them)")?;
    let (out, check, changed) = {
        let cfg = s.host.cfg.read().unwrap();
        let before = cfg.settings.get(&file);
        let (out, check) = settings::apply_update(&schema, before, &values);
        let changed = settings::changed(&schema, before, Some(&out));
        (out, check, changed)
    };
    if !check.ok() {
        return Err(check.message());
    }
    s.host.set_cfg(|c| {
        if out.is_empty() {
            c.settings.remove(&file);
        } else {
            c.settings.insert(file.clone(), out);
        }
    });
    let all_live = changed.iter().all(|(k, _)| schema.get(k).is_some_and(|d| d.live));
    if !all_live {
        s.manager.reload_after(&file, SETTINGS_RELOAD_DEBOUNCE);
    } else {
        for (key, value) in changed {
            // Not running: nothing to update; it starts with the saved values.
            if let Err(e) = s.manager.control(&file, Control::Set { key, value }) {
                log::debug!("scripts: live setting for {file} not delivered: {e}");
                break;
            }
        }
    }
    Ok(settings_view(&s, &file, &d))
}

/// Press a `button` setting of a running script (calls its `on_click`).
#[tauri::command]
pub async fn scripts_press(s: tauri::State<'_, Scripts>, file: String, key: String) -> Result<(), String> {
    let d = declared(&s, &file).await?;
    if !d.schema.is_some_and(|sc| sc.is_button(&key)) {
        return Err(format!("{file} has no button {key:?}"));
    }
    s.manager.control(&file, Control::Press(key))
}

// ---- avatar parameter suggestions ---------------------------------------------------

#[derive(Serialize)]
pub struct ParamSuggestions {
    items: Vec<Suggestion>,
    /// How many parameters are known in all.
    known: usize,
    /// A lookup of the current avatar's parameters started; ask again shortly.
    refreshing: bool,
}

/// Avatar parameters matching `query` (see `catalog` for the matching rules),
/// best first. Also refreshes the list from VRChat now and then.
#[tauri::command]
pub fn params_suggest(s: tauri::State<Scripts>, query: String, limit: Option<usize>) -> ParamSuggestions {
    let refreshing = s.osc_in.refresh_catalog();
    let cat = &s.osc_in.catalog;
    ParamSuggestions { items: cat.suggest(&query, limit.unwrap_or(12).min(100)), known: cat.len(), refreshing }
}
