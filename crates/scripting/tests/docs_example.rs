// Keeps the "react to arrivals" example in docs/SCRIPTING.md working.
mod common;

use std::time::Duration;

use common::*;
use nemurixr_scripting::{Limits, OscValue};

fn code_after(heading: &str) -> String {
    let doc = include_str!("../../../docs/SCRIPTING.md");
    let section = doc.split(heading).nth(1).expect("example section");
    let code = section.split("```lua").nth(1).expect("code block");
    code.split("```").next().unwrap().to_string()
}

fn example() -> String {
    code_after("## Example: react to arrivals")
}

#[test]
fn the_docs_example_runs() {
    let host = MockHost::new();
    host.set_param("ResetPulse", OscValue::Bool(false));
    host.set_param("Stage", OscValue::Int(3));
    host.set_param("Quiet", OscValue::Bool(false));
    *host.phase.lock().unwrap() = "sleep".into();
    let h = Harness::start_with(&example(), host, Limits::default());
    h.host.advance(6000);
    h.emit(joined("Stranger", "usr_s"));
    h.settle(Duration::from_millis(300));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    assert_eq!(h.host.sends(), ["ResetPulse=true", "Stage=0", "ResetPulse=false", "Quiet=true"]);
}

#[test]
fn the_settings_example_runs_with_defaults_and_stored_values() {
    let host = MockHost::new();
    host.set_param("ResetPulse", OscValue::Bool(false));
    host.set_param("Stage", OscValue::Int(3));
    let h = Harness::start_with(&code_after("## Settings"), host, Limits::default());
    h.host.advance(6000);
    h.emit(joined("Stranger", "usr_s"));
    h.settle(Duration::from_millis(300));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    assert!(h.logs().iter().all(|l| !l.starts_with("setting ")), "{:?}", h.logs());
    assert_eq!(h.host.sends(), ["ResetPulse=true", "Stage=0", "ResetPulse=false"]);
    assert!(h.host.chat.lock().unwrap().is_empty());

    let host = MockHost::new();
    host.set_param("Stage", OscValue::Int(3));
    host.set_settings(
        "test.lua",
        serde_json::json!({ "grace_ms": 0, "greeting": "hi", "skip": ["Bot"], "reset": ["Stage=1"] }),
    );
    let h = Harness::start_with(&code_after("## Settings"), host, Limits::default());
    h.emit(joined("Bot", "usr_b"));
    h.emit(joined("Friend", "usr_f"));
    h.settle(Duration::from_millis(300));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    assert_eq!(h.host.sends(), ["Stage=1"]);
    assert_eq!(*h.host.chat.lock().unwrap(), ["hi Friend"]);
}

#[test]
fn the_buttons_example_runs() {
    use nemurixr_scripting::Control;
    let h = Harness::start(&code_after("### Buttons and live settings"));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
    h.runner.control(Control::Set { key: "who".into(), value: serde_json::json!("Dee") }).unwrap();
    h.runner.control(Control::Set { key: "rate".into(), value: serde_json::json!(5) }).unwrap();
    h.runner.control(Control::Press("test".into())).unwrap();
    assert!(wait_for(Duration::from_secs(5), || !h.host.chat.lock().unwrap().is_empty()));
    assert_eq!(*h.host.chat.lock().unwrap(), ["Hello Dee"]);
    assert!(h.has_log("rate: 3 -> 5"), "{:?}", h.logs());
}
