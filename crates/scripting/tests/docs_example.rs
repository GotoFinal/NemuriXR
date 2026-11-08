// Keeps the "react to arrivals" example in docs/SCRIPTING.md working.
mod common;

use std::time::Duration;

use common::*;
use nemurixr_scripting::{Limits, OscValue};

fn example() -> String {
    let doc = include_str!("../../../docs/SCRIPTING.md");
    let section = doc.split("## Example: react to arrivals").nth(1).expect("example section");
    let code = section.split("```lua").nth(1).expect("code block");
    code.split("```").next().unwrap().to_string()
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
