// The scripts folder: first-run examples, enable flags, reload on change,
// failed scripts, event fan-out.
mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::*;
use nemurixr_scripting::{Event, Limits, ScriptInfo, ScriptManager, ScriptStatus};

fn temp_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("scripts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn info(m: &ScriptManager, file: &str) -> ScriptInfo {
    m.list().into_iter().find(|i| i.file == file).unwrap_or_else(|| panic!("{file} not listed"))
}

fn wait_status(m: &ScriptManager, file: &str, st: ScriptStatus) -> bool {
    wait_for(Duration::from_secs(5), || {
        m.tick();
        info(m, file).status == st
    })
}

#[test]
fn first_run_creates_an_empty_folder_and_new_scripts_stay_off() {
    let dir = temp_dir("first-run");
    let host = MockHost::new();
    let m = ScriptManager::new(dir.clone(), host.clone(), Limits::default());
    assert!(m.ensure_dir());
    assert!(dir.is_dir());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing is copied in");
    assert!(!m.ensure_dir(), "only on first run");

    let file = "guard.lua";
    std::fs::write(dir.join(file), include_str!("fixtures/guard.lua")).unwrap();
    m.tick();
    let i = info(&m, file);
    assert!(!i.enabled);
    assert_eq!(i.status, ScriptStatus::Stopped);
    assert!(!m.any_running(None));

    // Enabled: it compiles and runs.
    host.enabled.lock().unwrap().insert(file.into(), true);
    assert!(wait_status(&m, file, ScriptStatus::Running));
    assert!(wait_for(Duration::from_secs(5), || m.log().lines_for(file).contains(&"started".into())));
    assert!(m.any_running(Some(nemurixr_scripting::EventKind::PlayerJoined)));
    assert!(!m.any_running(Some(nemurixr_scripting::EventKind::Osc)));
}

#[test]
fn enable_disable_reload_and_errors() {
    let dir = temp_dir("lifecycle");
    std::fs::create_dir_all(&dir).unwrap();
    let host = MockHost::new();
    let m = ScriptManager::new(dir.clone(), host.clone(), Limits { error_limit: 2, ..Limits::default() });
    let file = "s.lua";
    std::fs::write(dir.join(file), r#"state.v = 1 on("player_joined", function(p) log("v1 " .. p.name) end)"#).unwrap();
    std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
    std::fs::write(dir.join("bad name.lua"), "ignored").unwrap();
    std::fs::write(dir.join("s.lua.bak"), "ignored").unwrap();
    m.tick();
    assert_eq!(m.list().len(), 1, "only valid *.lua names");
    assert_eq!(info(&m, file).status, ScriptStatus::Stopped);

    host.enabled.lock().unwrap().insert(file.into(), true);
    assert!(wait_status(&m, file, ScriptStatus::Running));
    let log = m.log().clone();
    assert!(wait_for(Duration::from_secs(5), || log.lines_for(file).contains(&"started".into())));
    m.emit(joined("A", "usr_a"));
    assert!(wait_for(Duration::from_secs(5), || log.lines_for(file).contains(&"v1 A".into())));

    // Edit → reload.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(dir.join(file), r#"on("player_joined", function(p) log(`v2 {p.name}`) end) "#).unwrap();
    m.tick();
    assert!(wait_for(Duration::from_secs(5), || log.lines_for(file).iter().filter(|l| *l == "started").count() == 2));
    m.emit(joined("B", "usr_b"));
    assert!(wait_for(Duration::from_secs(5), || log.lines_for(file).contains(&"v2 B".into())));
    assert!(!log.lines_for(file).contains(&"v1 B".into()));

    // Syntax error → Error, kept until the file changes.
    std::fs::write(dir.join(file), "on(").unwrap();
    m.tick();
    assert!(wait_status(&m, file, ScriptStatus::Error));
    assert!(info(&m, file).last_error.unwrap().contains("compile error"));
    m.tick();
    assert_eq!(info(&m, file).status, ScriptStatus::Error, "not retried while unchanged");
    let failures = m.alerts();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!((failures[0].file.as_str(), failures[0].key.as_str()), (file, ""));
    assert!(failures[0].text.contains("compile error"));

    // Fixed, but errors on every event → stopped and switched off.
    std::fs::write(dir.join(file), r#"on("player_joined", function(p) error("nope") end)"#).unwrap();
    assert!(wait_status(&m, file, ScriptStatus::Running));
    assert!(wait_for(Duration::from_secs(5), || log.lines_for(file).iter().filter(|l| *l == "started").count() == 3));
    m.emit(joined("C", "usr_c"));
    m.emit(joined("D", "usr_d"));
    assert!(wait_status(&m, file, ScriptStatus::Error));
    let i = info(&m, file);
    assert!(!i.enabled, "auto-disabled");
    assert!(i.last_error.unwrap().contains("nope"));
    assert_eq!(*host.disabled.lock().unwrap(), [file.to_string()]);
    assert!(m.alerts().iter().any(|a| a.file == file && a.text.contains("nope")), "still reported while auto-disabled");

    // Re-enabling retries.
    std::fs::write(dir.join(file), r#"log("ok")"#).unwrap();
    host.enabled.lock().unwrap().insert(file.into(), true);
    assert!(wait_status(&m, file, ScriptStatus::Running));
    assert!(m.alerts().is_empty());

    // Disabled → stopped; removed → gone.
    host.enabled.lock().unwrap().insert(file.into(), false);
    assert!(wait_status(&m, file, ScriptStatus::Stopped));
    std::fs::remove_file(dir.join(file)).unwrap();
    m.tick();
    assert!(m.list().is_empty());
}

#[test]
fn script_alerts_are_listed_until_the_script_stops() {
    let dir = temp_dir("alerts");
    std::fs::create_dir_all(&dir).unwrap();
    let host = MockHost::new();
    host.enabled.lock().unwrap().insert("a.lua".into(), true);
    let m = ScriptManager::new(dir.clone(), host.clone(), Limits::default());
    std::fs::write(dir.join("a.lua"), r#"alert("sign_in", "Not signed in")"#).unwrap();
    assert!(wait_status(&m, "a.lua", ScriptStatus::Running));
    assert!(wait_for(Duration::from_secs(5), || !m.alerts().is_empty()));
    let alerts = m.alerts();
    assert_eq!(
        alerts.iter().map(|a| (a.file.as_str(), a.key.as_str(), a.text.as_str())).collect::<Vec<_>>(),
        [("a.lua", "sign_in", "Not signed in")]
    );
    assert_eq!(info(&m, "a.lua").alerts, alerts);

    // Switched off by the user: neither its alerts nor a failure are shown.
    host.enabled.lock().unwrap().insert("a.lua".into(), false);
    assert!(wait_status(&m, "a.lua", ScriptStatus::Stopped));
    assert!(m.alerts().is_empty());
}

#[test]
fn reload_button_restarts_a_failed_script() {
    let dir = temp_dir("reload");
    std::fs::create_dir_all(&dir).unwrap();
    let host = MockHost::new();
    host.enabled.lock().unwrap().insert("r.lua".into(), true);
    let m = ScriptManager::new(dir.clone(), host, Limits::default());
    std::fs::write(dir.join("r.lua"), r#"error("startup")"#).unwrap();
    assert!(wait_status(&m, "r.lua", ScriptStatus::Error));
    let starts = || m.log().lines_for("r.lua").iter().filter(|l| l.contains("startup failed")).count();
    assert_eq!(starts(), 1);
    m.reload(Some("r.lua"));
    assert!(wait_for(Duration::from_secs(5), || starts() == 2));
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed() {
    let dir = temp_dir("symlink");
    std::fs::create_dir_all(&dir).unwrap();
    let outside = dir.with_extension("outside.lua");
    std::fs::write(&outside, "log(1)").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("link.lua")).unwrap();
    let m = ScriptManager::new(dir, MockHost::new(), Limits::default());
    m.tick();
    assert!(m.list().is_empty());
}

#[test]
fn events_reach_only_running_scripts() {
    let dir = temp_dir("fanout");
    std::fs::create_dir_all(&dir).unwrap();
    let host: Arc<MockHost> = MockHost::new();
    host.enabled.lock().unwrap().insert("on.lua".into(), true);
    for f in ["on.lua", "off.lua"] {
        std::fs::write(dir.join(f), r#"on("avatar_changed", function(a) log("got " .. a.avatar_id) end)"#).unwrap();
    }
    let m = ScriptManager::new(dir, host, Limits::default());
    m.tick();
    assert!(wait_for(Duration::from_secs(5), || m.log().lines_for("on.lua").contains(&"started".into())));
    m.emit(Event::AvatarChanged { avatar_id: "avtr_x".into() });
    assert!(wait_for(Duration::from_secs(5), || m.log().lines_for("on.lua").contains(&"got avtr_x".into())));
    assert!(m.log().lines_for("off.lua").is_empty());
}

#[test]
fn luau_files_run_too() {
    let dir = temp_dir("luau");
    std::fs::create_dir_all(&dir).unwrap();
    let host = MockHost::new();
    host.enabled.lock().unwrap().insert("typed.luau".into(), true);
    std::fs::write(dir.join("typed.luau"), "local n: number = 1\nn += 1\nlog(`n = {n}`)\n").unwrap();
    let m = ScriptManager::new(dir, host, Limits::default());
    assert!(wait_status(&m, "typed.luau", ScriptStatus::Running));
    assert!(wait_for(Duration::from_secs(5), || m.log().lines_for("typed.luau").contains(&"n = 2".into())));
}
