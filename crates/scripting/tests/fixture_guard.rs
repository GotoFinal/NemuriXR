// A made-up presence-reacting script (tests/fixtures/guard.lua) driven by
// simulated events: joins, leaves, rejoins, world changes, favourites, sleep,
// debounce cancellation and `#` restores.
mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use nemurixr_scripting::{Event, Limits, OscValue};

const SRC: &str = include_str!("fixtures/guard.lua");

/// RESET with the host's starting values (Pulse=false, Shown=true).
const RESET_SENDS: [&str; 5] = ["Pulse=true", "Shown=false", "Stage=0", "Pulse=false", "Shown=true"];
/// RESET cancelled during its @sleep: the `#` values are still put back.
const RESET_CANCELLED: [&str; 4] = ["Pulse=true", "Shown=false", "Pulse=false", "Shown=true"];
const QUIET_SENDS: [&str; 2] = ["Shown=false", "Stage=0"];

fn host() -> Arc<MockHost> {
    let h = MockHost::new();
    h.set_param("GuardOn", OscValue::Bool(true));
    h.set_param("Pulse", OscValue::Bool(false));
    h.set_param("Shown", OscValue::Bool(true));
    h.set_param("Stage", OscValue::Int(2));
    h
}

/// Started and past the start-up grace period.
fn started(host: Arc<MockHost>) -> Harness {
    let h = Harness::start_with(SRC, host, Limits::default());
    h.host.advance(6000);
    h
}

fn quiet(h: &Harness) -> Vec<String> {
    h.settle(Duration::from_millis(300));
    assert!(h.errors().is_empty(), "script errors: {:?}", h.errors());
    let s = h.host.sends();
    h.host.clear_sends();
    s
}

fn concat(parts: &[&[&str]]) -> Vec<String> {
    parts.iter().flat_map(|p| p.iter().map(|s| s.to_string())).collect()
}

fn world(left: bool) -> Event {
    Event::WorldChanged { world_id: "wrld_1".into(), instance: "wrld_1:1".into(), world_name: "W".into(), left }
}

#[test]
fn a_join_runs_the_reset_list_with_restores() {
    let h = started(host());
    h.emit(joined("Stranger", "usr_s"));
    assert_eq!(quiet(&h), RESET_SENDS);
}

#[test]
fn nothing_within_the_grace_period_after_start_or_a_world_change() {
    let h = Harness::start_with(SRC, host(), Limits::default());
    h.emit(joined("Early", "usr_e"));
    assert!(quiet(&h).is_empty());
    assert!(h.has_log("too soon"));
    h.host.advance(6000);
    h.emit(world(false));
    h.emit(joined("Burst", "usr_b"));
    assert!(quiet(&h).is_empty());
    h.host.advance(5001);
    h.emit(joined("Later", "usr_l"));
    assert_eq!(quiet(&h), RESET_SENDS);
}

#[test]
fn self_duplicate_and_rejoin_are_ignored() {
    let h = started(host());
    h.emit(Event::PlayerJoined(player("Me", Some("usr_me"), true)));
    assert!(quiet(&h).is_empty());
    h.emit(joined("A", "usr_a"));
    h.emit(joined("B", "usr_b"));
    quiet(&h);
    h.emit(joined("A", "usr_a"));
    assert!(quiet(&h).is_empty(), "already tracked");
    h.emit(left("A", "usr_a"));
    assert_eq!(quiet(&h), RESET_SENDS, "B is still here");
    h.emit(joined("A", "usr_a"));
    assert!(quiet(&h).is_empty());
    assert!(h.has_log("A rejoined; skipped"));
}

#[test]
fn leave_rules_and_favourites() {
    let host = host();
    host.add_favorite("usr_fav");
    let h = started(host);
    h.emit(left("Ghost", "usr_ghost"));
    assert!(quiet(&h).is_empty(), "never tracked");
    h.emit(joined("A", "usr_a"));
    quiet(&h);
    h.emit(left("A", "usr_a"));
    assert!(quiet(&h).is_empty(), "instance empty");
    h.emit(joined("Fav", "usr_fav"));
    h.emit(joined("B", "usr_b"));
    quiet(&h);
    h.emit(left("B", "usr_b"));
    assert!(quiet(&h).is_empty(), "a favourite is still here");
    h.emit(joined("C", "usr_c"));
    quiet(&h);
    h.emit(left("Fav", "usr_fav"));
    assert_eq!(quiet(&h), RESET_SENDS);
}

#[test]
fn a_world_change_cancels_a_running_guard_and_forgets_the_roster() {
    let h = started(host());
    h.emit(joined("A", "usr_a"));
    assert!(wait_for(Duration::from_secs(2), || h.host.sends().len() >= 2), "in the @sleep");
    h.emit(world(true));
    assert_eq!(quiet(&h), RESET_CANCELLED, "Stage never sent, # restored");
    h.host.advance(6000);
    h.emit(left("A", "usr_a"));
    assert!(quiet(&h).is_empty(), "A no longer tracked");
}

#[test]
fn a_newer_join_cancels_the_running_guard() {
    let host = host();
    *host.phase.lock().unwrap() = "sleep".into();
    let h = started(host);
    h.emit(joined("A", "usr_a"));
    assert!(wait_for(Duration::from_secs(2), || h.host.sends().len() >= 2));
    h.emit(joined("B", "usr_b"));
    let sends = quiet(&h);
    assert!(h.has_log("cancelled by a newer run"), "{:?}", h.logs());
    // First run: cancelled in its @sleep (no Stage, no quiet list); second: all.
    assert_eq!(sends, concat(&[&RESET_CANCELLED, &RESET_SENDS, &QUIET_SENDS]));
}

#[test]
fn sleep_gating() {
    let host = host();
    *host.phase.lock().unwrap() = "sleep".into();
    let h = started(host);
    h.emit(joined("A", "usr_a"));
    assert_eq!(quiet(&h), concat(&[&RESET_SENDS, &QUIET_SENDS]));
    // `#Shown` now remembers the value the quiet list left behind (false).
    *h.host.phase.lock().unwrap() = "prepare".into();
    h.emit(joined("B", "usr_b"));
    assert_eq!(quiet(&h), ["Pulse=true", "Shown=false", "Stage=0", "Pulse=false", "Shown=false"]);
    // A favourite present: no quiet list even when asleep.
    *h.host.phase.lock().unwrap() = "sleep".into();
    h.host.add_favorite("usr_fav");
    h.emit(joined("Fav", "usr_fav"));
    assert_eq!(quiet(&h).len(), 5, "reset only");
    assert_eq!(h.logs().iter().filter(|l| l.contains("quiet list")).count(), 1, "only A's run");
}

#[test]
fn the_enable_parameter_gates_the_reset_list() {
    let host = host();
    host.set_param("GuardOn", OscValue::Bool(false));
    let h = started(host);
    h.emit(joined("A", "usr_a"));
    assert!(quiet(&h).is_empty());
    h.host.set_param("GuardOn", OscValue::Int(0));
    h.emit(joined("B", "usr_b"));
    assert!(quiet(&h).is_empty());
    h.host.set_param("GuardOn", OscValue::Float(0.5));
    h.emit(joined("C", "usr_c"));
    assert_eq!(quiet(&h), RESET_SENDS);
    h.host.params.lock().unwrap().remove("GuardOn");
    h.emit(joined("D", "usr_d"));
    assert_eq!(quiet(&h), RESET_SENDS, "missing counts as on");
}

#[test]
fn players_without_ids_are_keyed_by_name() {
    let h = started(host());
    h.emit(Event::PlayerJoined(player("NoId", None, false)));
    assert_eq!(quiet(&h), RESET_SENDS);
    h.emit(Event::PlayerJoined(player("NoId", None, false)));
    assert!(quiet(&h).is_empty());
}

#[test]
fn stored_settings_change_what_it_does() {
    let host = host();
    *host.phase.lock().unwrap() = "sleep".into();
    host.set_param("Other", OscValue::Bool(true));
    host.set_settings(
        "test.lua",
        serde_json::json!({
            "grace_ms": 0,
            "enable_param": "Other",
            "quiet_when": "never",
            "reset": ["Stage=1"],
            "ignore": ["Bot"],
            "verbose": false,
        }),
    );
    let h = Harness::start_with(SRC, host, Limits::default());
    h.emit(joined("Bot", "usr_bot"));
    assert!(quiet(&h).is_empty(), "ignored by name");
    h.emit(joined("A", "usr_a"));
    assert_eq!(quiet(&h), ["Stage=1"], "no grace, own reset list, no quiet list while asleep");
    h.host.set_param("Other", OscValue::Bool(false));
    h.emit(joined("B", "usr_b"));
    assert!(quiet(&h).is_empty(), "gated by the configured parameter");
    assert!(!h.has_log("guard:"), "verbose off");
}

#[test]
fn an_invalid_stored_setting_falls_back_to_its_default() {
    let host = host();
    host.set_settings("test.lua", serde_json::json!({ "grace_ms": -5, "reset": "Stage=1", "quiet_when": "sometimes" }));
    let h = started(host);
    for key in ["grace_ms", "reset", "quiet_when"] {
        assert!(h.has_log(&format!("setting {key}: stored value")), "{key}: {:?}", h.logs());
    }
    h.emit(joined("A", "usr_a"));
    assert_eq!(quiet(&h), RESET_SENDS, "defaults");
}
