// Per-script settings: `settings { … }` from Lua — every type, order,
// validation and fallback, limits, undeclared stored keys, one declaration at
// the top level only, read-only values — and the manager side: dry runs of
// switched-off scripts and the debounced reload when settings change.
mod common;

use std::path::PathBuf;
use std::time::Duration;

use common::*;
use nemurixr_scripting::settings::{self, Kind, View};
use nemurixr_scripting::{Event, Limits, OscValue, Outcome, ScriptManager, ScriptStatus};
use serde_json::json;

const ALL_TYPES: &str = r##"
local cfg = settings {
    { key = "on",    type = "bool",   label = "On", default = true },
    { key = "grace", type = "number", label = "Grace (ms)", min = 0, max = 60000, step = 100, integer = true, default = 5000 },
    { key = "ratio", type = "number", min = 0, max = 1, step = 0.05, default = 0.25 },
    { key = "name",  type = "string", max_length = 16, default = "Flag" },
    { key = "mode",  type = "choice", options = { "status", "phase" }, default = "status" },
    { key = "names", type = "list",   group = "Lists", default = { "a", "b" } },
    { key = "reset", type = "lines",  group = "Lists", help = "param_script lines", default = { "#Pulse=true", "Stage=0" } },
}
log(`on={cfg.on} {type(cfg.on)}`)
log(`grace={cfg.grace} {type(cfg.grace)}`)
log(`ratio={cfg.ratio}`)
log(`name={cfg.name} mode={cfg.mode}`)
log(`names={table.concat(cfg.names, ",")} n={#cfg.names}`)
log(`reset={table.concat(cfg.reset, ";")}`)
on("player_joined", function(p) param_script(cfg.reset) end)
"##;

fn temp_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("settings-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn startup_error(h: &Harness) -> String {
    match h.outcome() {
        Some(Outcome::Error { message, .. }) => message,
        o => panic!("expected a startup error, got {o:?}; log {:?}", h.logs()),
    }
}

#[test]
fn every_type_reaches_the_script_with_its_default() {
    let h = Harness::start(ALL_TYPES);
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    for line in [
        "on=true boolean",
        "grace=5000 number",
        "ratio=0.25",
        "name=Flag mode=status",
        "names=a,b n=2",
        "reset=#Pulse=true;Stage=0",
    ] {
        assert!(h.has_log(line), "{line:?} not in {:?}", h.logs());
    }
    // The schema the Scripts tab gets, in declaration order.
    let d = h.runner.declared().expect("declared");
    let schema = d.schema.expect("schema");
    let keys: Vec<_> = schema.settings.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["on", "grace", "ratio", "name", "mode", "names", "reset"]);
    assert_eq!(schema.settings[1].kind, Kind::Number { min: Some(0.0), max: Some(60000.0), step: Some(100.0), integer: true });
    assert_eq!(schema.settings[1].default, json!(5000));
    assert_eq!(schema.settings[4].kind, Kind::Choice { options: vec!["status".into(), "phase".into()] });
    assert_eq!(schema.settings[5].group.as_deref(), Some("Lists"));
    assert_eq!(schema.settings[6].help.as_deref(), Some("param_script lines"));
    // A `lines` value goes straight into param_script.
    h.host.set_param("Pulse", OscValue::Bool(false));
    h.host.set_param("Stage", OscValue::Int(3));
    h.emit(joined("A", "usr_a"));
    h.settle(Duration::from_millis(300));
    assert_eq!(h.host.sends(), ["Pulse=true", "Stage=0", "Pulse=false"]);
}

#[test]
fn stored_values_are_used_when_valid_and_fall_back_otherwise() {
    let host = MockHost::new();
    host.set_settings(
        "test.lua",
        json!({
            "on": false,
            "grace": 250,
            "ratio": 2,              // over max
            "name": "Other",
            "mode": "nap",           // not an option
            "names": [],
            "reset": ["A=1", "@sleep nope"],  // kept: a param_script hint, not an error
        }),
    );
    let h = Harness::start_with(ALL_TYPES, host, Limits::default());
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    for line in ["on=false", "grace=250", "ratio=0.25", "name=Other mode=status", "names= n=0", "reset=A=1;@sleep nope"] {
        assert!(h.has_log(line), "{line:?} not in {:?}", h.logs());
    }
    assert!(h.has_log("setting ratio: stored value 2 ignored: must be at most 1; using the default"), "{:?}", h.logs());
    assert!(h.has_log("setting mode: stored value \"nap\" ignored"));
    assert_eq!(h.logs().iter().filter(|l| l.starts_with("setting ")).count(), 2);
}

#[test]
fn the_list_form_keeps_order_and_the_map_form_sorts_by_key() {
    let h = Harness::start(r#"settings { { key = "zeta", type = "bool" }, { key = "alpha", type = "bool" }, { key = "mid", type = "bool" } }"#);
    let keys: Vec<String> = h.runner.declared().unwrap().schema.unwrap().settings.iter().map(|s| s.key.clone()).collect();
    assert_eq!(keys, ["zeta", "alpha", "mid"]);
    let h = Harness::start(r#"settings { zeta = { type = "bool" }, alpha = { type = "bool" }, mid = { type = "bool" } }"#);
    let keys: Vec<String> = h.runner.declared().unwrap().schema.unwrap().settings.iter().map(|s| s.key.clone()).collect();
    assert_eq!(keys, ["alpha", "mid", "zeta"]);
}

#[test]
fn limits_and_bad_declarations_stop_the_script() {
    let many: Vec<String> = (0..=settings::MAX_SETTINGS).map(|i| format!("{{ key = \"k{i}\", type = \"bool\" }}")).collect();
    let h = Harness::start(&format!("settings {{ {} }}", many.join(", ")));
    assert!(startup_error(&h).contains("too many settings (max 64)"));

    let long = vec!["\"x\""; settings::MAX_ITEMS + 1].join(",");
    let h = Harness::start(&format!("settings {{ {{ key = \"l\", type = \"list\", default = {{ {long} }} }} }}"));
    assert!(startup_error(&h).contains("more than 1000"));

    let h = Harness::start(&format!("settings {{ {{ key = \"s\", type = \"string\", default = \"{}\" }} }}", "x".repeat(300)));
    assert!(startup_error(&h).contains("longer than 256 characters"));

    let h = Harness::start(r#"settings { { key = "n", type = "number", mn = 0 } }"#);
    let e = startup_error(&h);
    assert!(e.contains("test.lua:1") && e.contains("unknown field \"mn\""), "{e}");

    let h = Harness::start(r#"settings("nope")"#);
    assert!(startup_error(&h).contains("expected a table of settings"));
}

#[test]
fn stored_keys_the_script_does_not_declare_are_not_passed_on() {
    let host = MockHost::new();
    host.set_settings("test.lua", json!({ "kept": 1, "gone": ["x"] }));
    let h = Harness::start_with(
        r#"
        local cfg = settings { { key = "kept", type = "number" } }
        local n = 0
        for k in pairs(cfg) do n += 1 end
        log(`keys={n} kept={cfg.kept}`)
        local ok, err = pcall(function() return cfg.gone end)
        log(`gone ok={ok} {err}`)
        log(`raw={rawget(cfg, "gone")}`)
        "#,
        host,
        Limits::default(),
    );
    assert!(h.has_log("keys=1 kept=1"), "{:?}", h.logs());
    assert!(h.has_log("gone ok=false") && h.has_log("no setting named gone"), "{:?}", h.logs());
    assert!(h.has_log("raw=nil"));
    // …but saving from the Scripts tab keeps them in the config.
    let schema = h.runner.declared().unwrap().schema.unwrap();
    let stored = h.host.settings.lock().unwrap()["test.lua"].clone();
    let update = json!({ "kept": 2 }).as_object().unwrap().clone();
    let (out, check) = settings::apply_update(&schema, Some(&stored), &update);
    assert!(check.ok());
    assert_eq!(serde_json::Value::Object(out), json!({ "kept": 2, "gone": ["x"] }));
}

#[test]
fn settings_can_be_declared_once_and_only_at_the_top_level() {
    let h = Harness::start(
        r#"
        settings { { key = "a", type = "bool" } }
        local ok, err = pcall(settings, { { key = "b", type = "bool" } })
        log(`again: {ok} {err}`)
        "#,
    );
    assert!(h.has_log("again: false") && h.has_log("can only be called once"), "{:?}", h.logs());

    let h = Harness::start(r#"settings {} settings {}"#);
    assert!(startup_error(&h).contains("settings() can only be called once"));

    let h = Harness::start(
        r#"
        on("avatar_changed", function()
            local ok, err = pcall(settings, {})
            log(`handler: {ok} {err}`)
        end)
        after(0, function()
            local ok, err = pcall(settings, {})
            log(`timer: {ok} {err}`)
        end)
        "#,
    );
    h.emit(Event::AvatarChanged { avatar_id: "avtr_1".into() });
    assert!(h.wait_log("handler: false") && h.wait_log("timer: false"), "{:?}", h.logs());
    assert_eq!(h.logs().iter().filter(|l| l.contains("only be called at the top level")).count(), 2);
    // A script that never declares has no schema (and no error).
    assert_eq!(h.runner.declared().unwrap(), settings::Declared::default());
}

#[test]
fn values_are_read_only() {
    let h = Harness::start(
        r#"
        local cfg = settings {
            { key = "n", type = "number", default = 1 },
            { key = "l", type = "list", default = { "a" } },
        }
        local function try(name, f)
            local ok, err = pcall(f)
            log(`{name}: {ok} {err}`)
        end
        try("set", function() cfg.n = 2 end)
        try("new", function() cfg.x = 2 end)
        try("rawset", function() rawset(cfg, "n", 2) end)
        try("list", function() cfg.l[1] = "b" end)
        try("insert", function() table.insert(cfg.l, "b") end)
        try("meta", function() setmetatable(cfg, nil) end)
        log(`after: n={cfg.n} l={table.concat(cfg.l, ",")}`)
        "#,
    );
    for name in ["set", "new", "rawset", "list", "insert", "meta"] {
        assert!(h.has_log(&format!("{name}: false")), "{name}: {:?}", h.logs());
    }
    assert!(h.has_log("readonly"), "{:?}", h.logs());
    assert!(h.has_log("after: n=1 l=a"));
}

#[test]
fn a_switched_off_script_is_read_in_a_dry_run() {
    let dir = temp_dir("dry-run");
    std::fs::write(
        dir.join("off.lua"),
        r#"
        local cfg = settings { { key = "n", type = "number", default = 3 } }
        log("top level ran")
        osc_send("Flag", true)
        chatbox("hi")
        run_command("x")
        "#,
    )
    .unwrap();
    std::fs::write(dir.join("broken.lua"), r#"error("boom") settings {}"#).unwrap();
    let host = MockHost::new();
    host.allowed_commands.lock().unwrap().insert("x".into());
    host.set_settings("off.lua", json!({ "n": "three", "old": true }));
    let m = ScriptManager::new(dir, host.clone(), Limits::default());
    m.tick();
    let d = m.settings("off.lua").unwrap();
    assert_eq!(d.error, None);
    assert_eq!(d.schema.as_ref().unwrap().settings[0].key, "n");
    assert!(host.sent.lock().unwrap().is_empty() && host.chat.lock().unwrap().is_empty() && host.commands.lock().unwrap().is_empty(), "no host access");
    assert!(m.log().lines_for("off.lua").is_empty(), "a dry run doesn't log");
    assert_eq!(m.list().iter().find(|i| i.file == "off.lua").unwrap().status, ScriptStatus::Stopped);

    // What the Scripts tab shows.
    let stored = host.settings.lock().unwrap().get("off.lua").cloned();
    let v = View::build("off.lua", &d, stored.as_ref());
    assert_eq!(v.values["n"], json!(3));
    assert!(v.warnings["n"].contains("expected a number"));
    assert_eq!(v.unknown, ["old"]);

    // Failing before declaring: no schema, the error.
    let d = m.settings("broken.lua").unwrap();
    assert!(d.schema.is_none());
    assert!(d.error.unwrap().contains("boom"));
    assert!(m.settings("missing.lua").is_err());
}

#[test]
fn saving_settings_reloads_the_script_once_debounced() {
    let dir = temp_dir("reload");
    let file = "s.lua";
    std::fs::write(dir.join(file), r#"local cfg = settings { { key = "word", type = "string", default = "one" } } log("word " .. cfg.word)"#).unwrap();
    let host = MockHost::new();
    host.enabled.lock().unwrap().insert(file.into(), true);
    let m = ScriptManager::new(dir, host.clone(), Limits::default());
    m.tick();
    let words = || m.log().lines_for(file).into_iter().filter(|l| l.starts_with("word ")).collect::<Vec<_>>();
    assert!(wait_for(Duration::from_secs(5), || words() == ["word one"]));
    // From the running script, without a dry run.
    assert_eq!(m.settings(file).unwrap().schema.unwrap().settings[0].key, "word");

    // Three quick saves → one restart, with the last value.
    for w in ["two", "three", "four"] {
        host.set_settings(file, json!({ "word": w }));
        m.reload_after(file, Duration::from_millis(150));
        m.tick();
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(words(), ["word one"], "not before the debounce delay");
    assert!(m.next_reload().is_some());
    assert!(wait_for(Duration::from_secs(5), || {
        m.tick();
        words().len() == 2
    }));
    std::thread::sleep(Duration::from_millis(300));
    m.tick();
    assert_eq!(words(), ["word one", "word four"]);
    assert!(m.next_reload().is_none());
    assert!(m.log().lines_for(file).contains(&"settings changed; reloading".to_string()));
    assert_eq!(m.list()[0].status, ScriptStatus::Running);
}

#[test]
fn a_settings_change_retries_a_script_that_failed_at_startup() {
    let dir = temp_dir("retry");
    let file = "s.lua";
    std::fs::write(dir.join(file), r#"local cfg = settings { { key = "ok", type = "bool" } } if not cfg.ok then error("not ok") end"#).unwrap();
    let host = MockHost::new();
    host.enabled.lock().unwrap().insert(file.into(), true);
    let m = ScriptManager::new(dir, host.clone(), Limits::default());
    let status = |m: &ScriptManager| m.list()[0].status;
    assert!(wait_for(Duration::from_secs(5), || {
        m.tick();
        status(&m) == ScriptStatus::Error
    }));
    // Declared before it failed: the schema is still known.
    assert!(m.settings(file).unwrap().schema.is_some());
    host.set_settings(file, json!({ "ok": true }));
    m.reload_after(file, Duration::ZERO);
    assert!(wait_for(Duration::from_secs(5), || {
        m.tick();
        status(&m) == ScriptStatus::Running
    }));
}

// ---- buttons and live settings -------------------------------------------------

const CONTROLS: &str = r##"
local cfg = settings {
    { key = "who",   type = "string", label = "Name", default = "Ann", on_change = function(new, old, c)
        log(`who: {old} -> {new} (cfg.who={c.who})`)
    end },
    { key = "count", type = "number", integer = true, min = 0, max = 9, live = true, default = 1 },
    { key = "slow",  type = "bool" },
    { key = "go",    type = "button", label = "Go", on_click = function(c) go(c) end },
    { key = "boom",  type = "button", on_click = function() error("kaboom") end },
}
function go(c)
    assert(c == cfg, "on_click gets the settings table")
    log(`go: who={cfg.who} count={cfg.count}`)
    chatbox("hi " .. cfg.who)
end
"##;

#[test]
fn buttons_call_on_click_in_the_running_script() {
    use nemurixr_scripting::Control;
    let h = Harness::start(CONTROLS);
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    h.runner.control(Control::Press("go".into())).unwrap();
    assert!(h.wait_log("go: who=Ann count=1"), "{:?}", h.logs());
    assert!(h.has_log("button \"go\" pressed"));
    assert_eq!(*h.host.chat.lock().unwrap(), ["hi Ann"]);

    // An error in on_click is an ordinary handler error.
    h.runner.control(Control::Press("boom".into())).unwrap();
    assert!(wait_for(Duration::from_secs(5), || h.errors().iter().any(|e| e.contains("button \"boom\"") && e.contains("kaboom"))));
    assert!(h.runner.outcome().is_none(), "still running");

    // Not a button: ignored with a warning.
    h.runner.control(Control::Press("who".into())).unwrap();
    assert!(h.wait_log("no button \"who\""));
}

#[test]
fn live_settings_change_in_place_without_a_reload() {
    use nemurixr_scripting::Control;
    let h = Harness::start(CONTROLS);
    h.runner.control(Control::Set { key: "who".into(), value: json!("Bob") }).unwrap();
    assert!(h.wait_log("who: Ann -> Bob (cfg.who=Bob)"), "{:?}", h.logs());
    // `live = true` without on_change: just the value.
    h.runner.control(Control::Set { key: "count".into(), value: json!(4) }).unwrap();
    h.runner.control(Control::Press("go".into())).unwrap();
    assert!(h.wait_log("go: who=Bob count=4"), "{:?}", h.logs());
    assert_eq!(h.logs().iter().filter(|l| *l == "started").count(), 1, "never restarted");

    // Invalid values and non-live settings are refused; the value stays.
    h.runner.control(Control::Set { key: "count".into(), value: json!(99) }).unwrap();
    assert!(h.wait_log("setting count: must be at most 9; ignored"));
    h.runner.control(Control::Set { key: "slow".into(), value: json!(true) }).unwrap();
    assert!(h.wait_log("\"slow\" can't change while the script runs"));
    h.runner.control(Control::Press("go".into())).unwrap();
    assert!(wait_for(Duration::from_secs(5), || h.logs().iter().filter(|l| l.contains("go: who=Bob count=4")).count() == 2));
}

#[test]
fn a_stopped_script_takes_no_controls() {
    use nemurixr_scripting::Control;
    let h = Harness::start(CONTROLS);
    h.runner.stop();
    assert_eq!(h.outcome(), Some(Outcome::Stopped));
    assert!(h.runner.control(Control::Press("go".into())).is_err());
}

#[test]
fn the_manager_routes_controls_to_the_running_script() {
    use nemurixr_scripting::Control;
    let dir = temp_dir("controls");
    std::fs::write(dir.join("c.lua"), CONTROLS).unwrap();
    let host = MockHost::new();
    let m = ScriptManager::new(dir, host.clone(), Limits::default());
    m.tick();
    assert!(m.control("c.lua", Control::Press("go".into())).unwrap_err().contains("isn't running"));
    assert!(m.control("nope.lua", Control::Press("go".into())).is_err());
    host.enabled.lock().unwrap().insert("c.lua".into(), true);
    m.tick();
    assert!(wait_for(Duration::from_secs(5), || m.log().lines_for("c.lua").iter().any(|l| l == "started")));
    m.control("c.lua", Control::Set { key: "who".into(), value: json!("Cy") }).unwrap();
    m.control("c.lua", Control::Press("go".into())).unwrap();
    assert!(wait_for(Duration::from_secs(5), || host.chat.lock().unwrap().contains(&"hi Cy".to_string())));
    // The declared schema marks what's live.
    let d = m.settings("c.lua").unwrap();
    let live: Vec<_> = d.schema.unwrap().settings.iter().map(|s| (s.key.clone(), s.live)).collect();
    assert_eq!(live, [("who".into(), true), ("count".into(), true), ("slow".into(), false), ("go".into(), true), ("boom".into(), true)]);
}
