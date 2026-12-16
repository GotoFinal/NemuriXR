// Runtime behaviour: event dispatch, state, timers, debounce cancellation and
// the sandbox limits.
mod common;

use std::time::{Duration, Instant};

use common::*;
use nemurixr_scripting::{Event, Limits, OscValue, Outcome, ParamType, Stamped};

#[test]
fn dispatches_events_with_their_fields_and_keeps_state() {
    let h = Harness::start(
        r##"
        local GREETING = "hi"
        state.count = 0
        local function greet(name) return GREETING .. " " .. name end   -- top-level local inside a function
        on("player_joined", function(p)
            state.count += 1
            log(`{greet(p.name)} id={p.user_id} local={p.is_local} n={state.count}`)
        end)
        on("sleep_phase", function(e) log(`phase {e.old}->{e.new} by {e.trigger} ({e.phase})`) end)
        on("world_changed", function(w) log(`world {w.world_id} {w.instance} {w.world_name} left={w.left}`) end)
        on("avatar_changed", function(a) log("avatar " .. a.avatar_id) end)
        on("osc", function(o) log(`osc {o.name}={o.value}`) end)
        "##,
    );
    h.emit(joined("Alice", "usr_a"));
    h.emit(Event::PlayerJoined(player("Bob", None, false)));
    h.emit(Event::SleepPhase { old: "awake".into(), new: "sleep".into(), trigger: "detection".into() });
    h.emit(Event::WorldChanged { world_id: "wrld_1".into(), instance: "wrld_1:123".into(), world_name: "Home".into(), left: false });
    h.emit(Event::AvatarChanged { avatar_id: "avtr_9".into() });
    h.emit(Event::Osc { name: "Go/Stationary".into(), value: OscValue::Bool(true) });
    let ok = h.wait_log("osc Go/Stationary=true");
    assert!(ok, "{:?} {:?}", h.logs(), h.errors());
    let logs = h.logs();
    assert!(logs.contains(&"hi Alice id=usr_a local=false n=1".to_string()), "{logs:?}");
    assert!(logs.contains(&"hi Bob id=nil local=false n=2".to_string()), "nil id, state persisted: {logs:?}");
    assert!(logs.contains(&"phase awake->sleep by detection (sleep)".to_string()));
    assert!(logs.contains(&"world wrld_1 wrld_1:123 Home left=false".to_string()));
    assert!(logs.contains(&"avatar avtr_9".to_string()));
}

#[test]
fn events_from_before_the_script_started_are_ignored() {
    let h = Harness::start(r##"on("player_joined", function(p) log("join " .. p.name) end)"##);
    h.runner.send(&Stamped { at_ms: nemurixr_scripting::wall_ms() - 60_000, event: joined("Old", "usr_old") });
    h.emit(joined("New", "usr_new"));
    assert!(h.wait_log("join New"));
    assert!(!h.has_log("join Old"));
}

#[test]
fn unknown_events_are_rejected_at_startup() {
    let h = Harness::start(r##"on("player_join", function(p) end)"##);
    match h.outcome() {
        Some(Outcome::Error { message, disabled: false }) => assert!(message.contains("unknown event"), "{message}"),
        o => panic!("{o:?}"),
    }
}

#[test]
fn handlers_of_one_script_never_overlap() {
    let h = Harness::start(
        r##"
        state.busy = false
        on("player_joined", function(p)
            if state.busy then log("OVERLAP") end
            state.busy = true
            local x = 0
            for i = 0, 19999 do x += i end
            state.busy = false
            log("done " .. p.name)
        end)
        "##,
    );
    for i in 0..5 {
        h.emit(joined(&format!("p{i}"), &format!("usr_{i}")));
    }
    assert!(h.wait_log("done p4"));
    assert!(!h.has_log("OVERLAP"));
}

#[test]
fn after_and_every_timers() {
    let h = Harness::start(
        r##"
        state.ticks = 0
        after(30, function() log("after fired") end)
        local id = every(50, function()
            state.ticks += 1
            log("tick " .. state.ticks)
        end)
        after(400, function()
            cancel(id)
            log("cancelled ticks")
        end)
        "##,
    );
    assert!(h.wait_log("after fired"));
    assert!(h.wait_log("tick 3"));
    assert!(h.wait_log("cancelled ticks"));
    let n = h.logs().iter().filter(|l| l.starts_with("tick")).count();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.logs().iter().filter(|l| l.starts_with("tick")).count(), n, "no ticks after cancel");
    assert!(n >= 5, "{n}");
}

#[test]
fn every_rejects_tiny_intervals() {
    let h = Harness::start(r##"every(1, function() end)"##);
    assert!(matches!(h.outcome(), Some(Outcome::Error { .. })));
}

#[test]
fn debounce_replaces_a_pending_run() {
    let h = Harness::start(
        r##"
        on("player_joined", function(p)
            debounce("k", 150, function() log("ran for " .. p.name) end)
        end)
        "##,
    );
    h.emit(joined("first", "usr_1"));
    std::thread::sleep(Duration::from_millis(40));
    h.emit(joined("second", "usr_2"));
    assert!(h.wait_log("ran for second"));
    std::thread::sleep(Duration::from_millis(250));
    assert!(!h.has_log("ran for first"), "{:?}", h.logs());
}

#[test]
fn debounce_cancels_a_running_run_at_its_next_wait() {
    let host = MockHost::new();
    host.set_param("A", OscValue::Bool(false));
    host.set_param("B", OscValue::Int(0));
    let h = Harness::start_with(
        r##"
        on("player_joined", function(p)
            debounce("k", 0, function()
                log("start " .. p.name)
                param_script({ "#A=true", "@sleep 300", "B=1" })
                log("end " .. p.name)
            end)
        end)
        "##,
        host.clone(),
        Limits::default(),
    );
    h.emit(joined("first", "usr_1"));
    assert!(h.wait_log("start first"));
    std::thread::sleep(Duration::from_millis(80));
    h.emit(joined("second", "usr_2"));
    assert!(h.wait_log("end second"));
    h.settle(Duration::from_millis(150));
    assert!(!h.has_log("end first"), "first run cancelled: {:?}", h.logs());
    assert!(h.has_log("cancelled by a newer run"));
    // first: A=true … (cancelled in @sleep) restore A=false; second: A=true, B=1, restore A=false.
    assert_eq!(h.host.sends(), ["A=true", "A=false", "A=true", "B=1", "A=false"]);
    assert!(h.errors().is_empty(), "{:?}", h.errors());
}

#[test]
fn cancel_by_key_drops_a_pending_debounce() {
    let h = Harness::start(
        r##"
        on("player_joined", function(p) debounce("k", 100, function() log("ran") end) end)
        on("player_left", function(p) log("cancel=" .. tostring(cancel("k"))) end)
        "##,
    );
    h.emit(joined("a", "usr_a"));
    h.emit(left("a", "usr_a"));
    assert!(h.wait_log("cancel=true"));
    std::thread::sleep(Duration::from_millis(250));
    assert!(!h.has_log("ran"));
}

/// The waiting run is cancelled inside `pcall`, `xpcall` or a coroutine; none
/// of them may hand the cancellation back to the script.
#[test]
fn a_cancelled_run_cannot_be_caught_or_keep_sending() {
    for catch in [
        r#"local ok, e = pcall(param_script, { "@sleep 300" })
           if not ok then log("caught " .. tostring(e)) end"#,
        r#"xpcall(function() param_script({ "@sleep 300" }) end,
                  function(e) log("caught " .. tostring(e)) return e end)"#,
        r#"local co = coroutine.create(function() param_script({ "@sleep 300" }) end)
           local ok, e = coroutine.resume(co)
           if not ok then log("caught " .. tostring(e)) end"#,
        r#"local ok = pcall(coroutine.wrap(function() param_script({ "@sleep 300" }) end))
           if not ok then log("caught") end"#,
    ] {
        let host = MockHost::new();
        host.set_param("A", OscValue::Int(0));
        let src = format!(
            r##"
            on("player_joined", function(p)
                debounce("k", 0, function()
                    {catch}
                    osc_send("A", 5)
                    log("after " .. p.name)
                end)
            end)
            "##
        );
        let h = Harness::start_with(&src, host, Limits::default());
        h.emit(joined("first", "usr_1"));
        std::thread::sleep(Duration::from_millis(60));
        h.emit(joined("second", "usr_2"));
        assert!(h.wait_log("after second"), "{catch}: {:?} {:?}", h.logs(), h.errors());
        h.settle(Duration::from_millis(100));
        assert!(!h.has_log("caught"), "{catch}: {:?}", h.logs());
        assert!(!h.has_log("after first"), "{catch}");
        assert_eq!(h.host.sends(), ["A=5"], "only the second run sent ({catch})");
        assert!(h.errors().is_empty(), "{catch}: {:?}", h.errors());
    }
}

#[test]
fn malformed_param_script_lines_warn_and_the_rest_runs() {
    let host = MockHost::new();
    host.set_param("A", OscValue::Int(0));
    host.set_param("B", OscValue::Bool(false));
    host.set_param("C", OscValue::Float(0.0));
    let h = Harness::start_with(
        r##"
        on("player_joined", function(p)
            local n = param_script({ "A=1", "@sleep x", "#B=true", "", "@sleep 20", "=3", "C=0.5" })
            log("set " .. n)
        end)
        "##,
        host,
        Limits::default(),
    );
    h.emit(joined("a", "usr_a"));
    assert!(h.wait_log("set 3"));
    assert_eq!(h.host.sends(), ["A=1", "B=true", "C=0.5", "B=false"], "valid lines in order, # restored");
    let warns = || h.log.since(0).into_iter().filter(|l| l.level == "warn").map(|l| l.text).collect::<Vec<_>>();
    let w = warns();
    assert_eq!(w.len(), 3, "{w:?}");
    assert!(w[0].starts_with(r#"param_script: line 2 "@sleep x" skipped"#), "{}", w[0]);
    assert!(w[1].starts_with(r#"param_script: line 4 "" skipped"#), "{}", w[1]);
    assert!(w[2].starts_with(r#"param_script: line 6 "=3" skipped"#), "{}", w[2]);
    assert!(h.errors().is_empty(), "warnings, not errors: {:?}", h.errors());

    // The same list again: runs again, but the warnings aren't repeated.
    h.host.clear_sends();
    h.emit(joined("b", "usr_b"));
    assert!(wait_for(Duration::from_secs(5), || h.logs().iter().filter(|l| *l == "set 3").count() == 2));
    assert_eq!(h.host.sends(), ["A=1", "B=true", "C=0.5", "B=false"]);
    assert_eq!(warns().len(), 3, "rate-limited");
}

#[test]
fn param_script_takes_a_multi_line_string_too() {
    let host = MockHost::new();
    host.set_param("A", OscValue::Int(0));
    host.set_param("B", OscValue::Bool(false));
    let h = Harness::start_with(
        r##"
        local n = param_script([[
            A=2

            #B=true
        ]])
        log("set " .. n)
        "##,
        host,
        Limits::default(),
    );
    assert!(h.wait_log("set 2"), "{:?} {:?}", h.logs(), h.errors());
    assert_eq!(h.host.sends(), ["A=2", "B=true", "B=false"]);
}

#[test]
fn osc_send_coerces_to_the_parameter_type() {
    let host = MockHost::new();
    host.set_param("Flag", OscValue::Bool(false));
    host.set_param("Stage", OscValue::Int(0));
    host.set_param("Blend", OscValue::Float(0.0));
    let h = Harness::start_with(
        r##"
        log("known=" .. tostring(osc_send("Flag", 1)))
        osc_send("Stage", 2.9)
        osc_send("Blend", true)
        osc_send("Flag", "1.0")
        log("unknown=" .. tostring(osc_send("Other", 3)))
        log(`get={osc_get("Stage", -1)} missing={osc_get("Nope", -1)} nil={osc_get("Nope")}`)
        if not pcall(osc_send, "Flag", {}) then log("bad value rejected") end
        if not pcall(osc_send, "/etc/x", 1) then log("bad name rejected") end
        "##,
        host,
        Limits::default(),
    );
    assert!(h.wait_log("bad name rejected"), "{:?} {:?}", h.logs(), h.errors());
    assert_eq!(h.host.sends(), ["Flag=true", "Stage=2", "Blend=1", "Flag=true", "Other=3"]);
    assert!(h.has_log("known=true"));
    assert!(h.has_log("unknown=false"));
    assert!(h.has_log("get=2 missing=-1 nil=nil"));
    assert!(h.has_log("bad value rejected"));
    assert_eq!(h.host.params.lock().unwrap()["Stage"], (ParamType::Int, OscValue::Int(2)));
    // Unknown type: a whole number goes out as an int.
    assert_eq!(h.host.sent.lock().unwrap()[4].2, OscValue::Int(3));
}

#[test]
fn host_api_surface() {
    let host = MockHost::new();
    host.allowed_commands.lock().unwrap().insert("lights_off".into());
    host.add_favorite("usr_fav");
    *host.players.lock().unwrap() = vec![player("Me", Some("usr_me"), true), player("Fav", Some("usr_fav"), false)];
    *host.status.lock().unwrap() = nemurixr_scripting::MyStatus { status: "busy".into(), description: "sleep".into() };
    let h = Harness::start_with(
        r##"
        log(`ran={run_command("lights_off")} other={run_command("rm -rf /")}`)
        log(`fav={is_favorite("usr_fav", "friend")} not={is_favorite("usr_x", "friend")} nil={is_favorite(nil, "friend")}`)
        log(`players={#players()} first_local={players()[1].is_local}`)
        log(`me={me().id}/{me().name}/{me().signed_in}`)
        log(`status={my_status().status}/{my_status().description} phase={sleep_phase()}`)
        log(`chat={chatbox("hello")}`)
        print("printed", 1, true)
        debug("detail")
        log(`now_ok={now() > 1700000000000}`)
        "##,
        host,
        Limits::default(),
    );
    assert!(h.wait_log("now_ok=true"), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.has_log("ran=true other=false"));
    assert!(h.has_log("fav=true not=false nil=false"));
    assert!(h.has_log("players=2 first_local=true"));
    assert!(h.has_log("me=usr_me/Me/true"));
    assert!(h.has_log("status=busy/sleep phase=awake"));
    assert!(h.has_log("chat=true"));
    assert!(h.has_log("printed\t1\ttrue"));
    assert!(h.log.since(0).iter().any(|l| l.level == "debug" && l.text == "detail"));
    assert_eq!(*h.host.commands.lock().unwrap(), ["lights_off"]);
    assert_eq!(*h.host.chat.lock().unwrap(), ["hello"]);
}

// ---- sandbox ---------------------------------------------------------------

fn startup_error(src: &str, limits: Limits) -> String {
    let h = Harness::start_with(src, MockHost::new(), limits);
    match h.outcome() {
        Some(Outcome::Error { message, .. }) => message,
        o => panic!("expected an error, got {o:?}"),
    }
}

#[test]
fn no_require_load_or_environment_access() {
    for src in [
        r#"require("x")"#,
        r#"loadstring("return 1")()"#,
        r#"load("return 1")()"#,
        r#"dofile("/etc/passwd")"#,
        r#"getfenv(1)"#,
        r#"setfenv(1, {})"#,
        r#"string.dump(print)"#,
        r#"io.open("/etc/passwd")"#,
        r#"os.execute("true")"#,
        r#"os.getenv("HOME")"#,
        r#"os.remove("/tmp/x")"#,
        r#"debug.info(1, "f")"#,
        r#"debug.getinfo(1)"#,
    ] {
        let m = startup_error(src, Limits::default());
        assert!(
            m.starts_with("startup failed:") && (m.contains("attempt to call a nil value") || m.contains("attempt to index nil")),
            "{src}: {m}"
        );
    }

    // What is there.
    let h = Harness::start(
        r##"
        local function keys(t)
            local k = {}
            for n in pairs(t) do table.insert(k, n) end
            table.sort(k)
            return table.concat(k, ",")
        end
        log("os=" .. keys(os) .. " debug=" .. keys(debug))
        log(`types={type(require)},{type(load)},{type(loadstring)},{type(getfenv)},{type(setfenv)},{type(io)},{type(string.dump)}`)
        log(`clock={type(os.clock())} time={type(os.time())} date={type(os.date("%Y"))}`)
        "##,
    );
    assert!(h.wait_log("date="), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.has_log("os=clock,date,time debug=traceback"), "{:?}", h.logs());
    assert!(h.has_log("types=nil,nil,nil,nil,nil,nil,nil"));
    assert!(h.has_log("clock=number time=number date=string"));
}

#[test]
fn bytecode_is_never_loaded() {
    let bytecode = mlua::chunk::Compiler::new().compile(r#"log("from bytecode")"#).unwrap();
    let src = String::from_utf8_lossy(&bytecode).into_owned();
    let h = Harness::start(&src);
    match h.outcome() {
        Some(Outcome::Error { message, .. }) => assert!(message.starts_with("compile error"), "{message}"),
        o => panic!("{o:?}"),
    }
    assert!(!h.has_log("from bytecode"));
}

#[test]
fn shared_globals_and_builtin_metatables_are_read_only() {
    let h = Harness::start(
        r##"
        local function fails(f)
            local ok, e = pcall(f)
            return not ok
        end
        log(`string={fails(function() string.upper = nil end)}`)
        log(`math={fails(function() math.floor = function() return 0 end end)}`)
        log(`rawset={fails(function() rawset(string, "x", 1) end)}`)
        log(`setmeta_string={fails(function() setmetatable(string, {}) end)}`)
        log(`string_meta={fails(function() getmetatable("").__index = {} end)}`)
        log(`setmeta_G={fails(function() setmetatable(_G, {}) end)} meta_G={getmetatable(_G)}`)
        log(`debug_meta={fails(function() setmetatable(debug, {}) end)}`)
        -- The script's own globals are ordinary.
        myglobal = 1
        _G.other = 2
        string = "mine"   -- shadows the library for this script only
        log(`own={myglobal},{other},{string},{_G.string}`)
        "##,
    );
    assert!(h.wait_log("own="), "{:?} {:?}", h.logs(), h.errors());
    for l in ["string=true", "math=true", "rawset=true", "setmeta_string=true", "string_meta=true", "setmeta_G=true meta_G=locked", "debug_meta=true"] {
        assert!(h.has_log(l), "{l}: {:?}", h.logs());
    }
    assert!(h.has_log("own=1,2,mine,mine"), "{:?}", h.logs());

    // Another script is unaffected.
    let other = Harness::start(r##"log(`upper={string.upper("x")}`)"##);
    assert!(other.wait_log("upper=X"));
}

#[test]
fn step_budget_stops_endless_loops() {
    let m = startup_error("local x = 0 while true do x += 1 end", Limits::default());
    assert!(m.contains("steps"), "{m}");
    let m = startup_error("repeat local t = {} until false", Limits::default());
    assert!(m.contains("steps"), "{m}");

    // In a handler: an error, the script keeps running.
    let h = Harness::start(
        r##"on("player_joined", function(p) while true do end end) on("player_left", function(p) log("still alive") end)"##,
    );
    h.emit(joined("a", "usr_a"));
    h.emit(left("a", "usr_a"));
    assert!(h.wait_log("still alive"));
    assert!(h.errors().iter().any(|e| e.contains("steps")), "{:?}", h.errors());
}

#[test]
fn the_step_budget_cannot_be_caught() {
    for src in [
        "local ok = pcall(function() while true do end end) log('survived')",
        "xpcall(function() while true do end end, function(e) log('handler') return e end) log('survived')",
        "xpcall(function() while true do end end, function(e) while true do end end) log('survived')",
        "while true do pcall(function() while true do end end) end",
        "local co = coroutine.create(function() while true do end end) coroutine.resume(co) log('survived')",
        "pcall(coroutine.wrap(function() while true do end end)) log('survived')",
    ] {
        let h = Harness::start_with(src, MockHost::new(), Limits::default());
        match h.outcome() {
            Some(Outcome::Error { message, .. }) => assert!(message.contains("steps"), "{src}: {message}"),
            o => panic!("{src}: {o:?}"),
        }
        assert!(!h.has_log("survived") && !h.has_log("handler"), "{src}: {:?}", h.logs());
    }
}

#[test]
fn pathological_patterns_are_interrupted_too() {
    // Lua patterns can backtrack for ages inside one string.find call; Luau
    // runs the interrupt in the matcher, so the step budget still applies.
    let m = startup_error(r##"local s = string.rep("a", 20000) string.find(s, ".-.-.-.-.-.-.-b")"##, Limits::default());
    assert!(m.contains("steps"), "{m}");
}

#[test]
fn wall_clock_timeout_even_when_caught() {
    let limits = Limits { max_steps: 0, busy_timeout: Duration::from_millis(200), ..Limits::default() };
    let start = Instant::now();
    let m = startup_error("pcall(function() while true do end end) log('survived')", limits);
    assert!(m.contains("took longer"), "{m}");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn waits_do_not_count_against_the_busy_timeout() {
    let limits = Limits { busy_timeout: Duration::from_millis(150), ..Limits::default() };
    let h = Harness::start_with(r##"param_script({ "@sleep 400" }) log("slept fine")"##, MockHost::new(), limits);
    assert!(h.wait_log("slept fine"));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
}

#[test]
fn steps_spent_by_handlers_during_a_wait_do_not_count_against_it() {
    let host = MockHost::new();
    let limits = Limits { max_steps: 20_000, ..Limits::default() };
    let h = Harness::start_with(
        r##"
        on("player_joined", function(p)
            local x = 0
            for i = 1, 15000 do x += i end
            log("busy " .. p.name)
        end)
        param_script({ "@sleep 300" })
        log("slept fine")
        "##,
        host,
        limits,
    );
    // The top level is still waiting; each join runs during its wait.
    std::thread::sleep(Duration::from_millis(30));
    for i in 0..3 {
        h.emit(joined(&format!("p{i}"), &format!("usr_{i}")));
    }
    assert!(h.wait_log("slept fine"), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.wait_log("busy p2"));
    assert!(h.errors().is_empty(), "{:?}", h.errors());
}

#[test]
fn total_timeout_caps_waits_too() {
    let limits = Limits { total_timeout: Duration::from_millis(200), ..Limits::default() };
    let m = startup_error(r##"param_script({ "@sleep 5000" })"##, limits);
    assert!(m.contains("took longer"), "{m}");
}

#[test]
fn memory_and_depth_limits() {
    // max_steps 0: the memory limit, not the step budget, has to stop these.
    let limits = Limits { max_steps: 0, ..Limits::default() };
    let m = startup_error(r##"local s = "xxxxxxxx" while true do s = s .. s end"##, limits.clone());
    assert!(m.contains("out of memory"), "{m}");
    let m = startup_error("local a = {} while true do table.insert(a, 1) end", limits.clone());
    assert!(m.contains("out of memory"), "{m}");
    let m = startup_error(r##"local t = {} for i = 1, 1e9 do t[i] = string.rep("x", 1000) .. i end"##, limits);
    assert!(m.contains("out of memory"), "{m}");
    let m = startup_error("local function f(n) return f(n + 1) + 1 end f(0)", Limits::default());
    assert!(m.contains("call depth"), "{m}");
}

#[test]
fn a_memory_bomb_in_a_handler_does_not_take_the_script_down() {
    let h = Harness::start(
        r##"
        on("player_joined", function(p)
            local parts = {}
            for i = 1, 1e7 do parts[i] = string.rep("x", 512) end
        end)
        on("player_left", function(p) log("still alive " .. #string.rep("y", 1024 * 1024)) end)
        "##,
    );
    h.emit(joined("a", "usr_a"));
    h.emit(left("a", "usr_a"));
    assert!(h.wait_log("still alive 1048576"), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.errors().iter().any(|e| e.contains("out of memory")), "{:?}", h.errors());
}

#[test]
fn coroutines_work_but_cannot_escape_the_limits() {
    let host = MockHost::new();
    host.set_param("A", OscValue::Int(0));
    host.set_param("B", OscValue::Int(0));
    // Ordinary use, including a wait inside a coroutine.
    let h = Harness::start_with(
        r##"
        local gen = coroutine.wrap(function()
            for i = 1, 3 do coroutine.yield(i) end
        end)
        log(`gen={gen()},{gen()},{gen()}`)
        coroutine.wrap(function() param_script({ "A=1", "@sleep 10", "B=2" }) end)()
        log("waited in a coroutine")
        on("player_joined", function(p) coroutine.yield() end)   -- not inside a coroutine: an error
        on("player_left", function(p) log("still alive") end)
        "##,
        host,
        Limits::default(),
    );
    assert!(h.wait_log("waited in a coroutine"), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.has_log("gen=1,2,3"));
    assert_eq!(h.host.sends(), ["A=1", "B=2"]);
    h.emit(joined("a", "usr_a"));
    h.emit(left("a", "usr_a"));
    assert!(h.wait_log("still alive"));
    assert!(h.errors().iter().any(|e| e.contains("yield")), "{:?}", h.errors());

    // Endless resume loops hit the step budget, also from inside coroutines.
    let m = startup_error(
        "local co = coroutine.wrap(function() while true do coroutine.yield() end end) while true do co() end",
        Limits::default(),
    );
    assert!(m.contains("steps"), "{m}");
    let m = startup_error(
        r##"
        local co = coroutine.create(function() while true do end end)
        local ok = coroutine.resume(co)
        log("resumed " .. tostring(ok))
        "##,
        Limits::default(),
    );
    assert!(m.contains("steps"), "{m}");
    // Masses of coroutines hit the memory limit.
    let m = startup_error(
        "local t = {} for i = 1, 1e8 do t[i] = coroutine.create(function() end) end",
        Limits { max_steps: 0, ..Limits::default() },
    );
    assert!(m.contains("out of memory"), "{m}");
    // Coroutines nested without end hit Luau's C stack limit (an error, not a crash).
    let m = startup_error(
        "local function nest() return coroutine.wrap(function() return nest()() end) end nest()()",
        Limits::default(),
    );
    assert!(m.starts_with("startup failed"), "{m}");
}

#[test]
fn repeated_errors_stop_and_disable_the_script() {
    let limits = Limits { error_limit: 3, ..Limits::default() };
    let h = Harness::start_with(r##"on("player_joined", function(p) error("boom") end)"##, MockHost::new(), limits);
    for i in 0..3 {
        h.emit(joined(&format!("p{i}"), &format!("usr_{i}")));
    }
    match h.outcome() {
        Some(Outcome::Error { message, disabled: true }) => assert!(message.contains("boom"), "{message}"),
        o => panic!("{o:?}"),
    }
}

#[test]
fn errors_name_the_file_and_line() {
    let h = Harness::start(
        r##"
        on("player_joined", function(p)
            local t = nil
            return t.x
        end)
        on("player_left", function(p)
            every(1, function() end)
        end)
        "##,
    );
    h.emit(joined("a", "usr_a"));
    h.emit(left("a", "usr_a"));
    assert!(wait_for(Duration::from_secs(5), || h.errors().len() == 2), "{:?}", h.errors());
    let e = h.errors();
    assert!(e[0].starts_with("player_joined: test.lua:4: attempt to index nil"), "{}", e[0]);
    assert!(e[1].starts_with("player_left: test.lua:7: every(): interval must be at least 50 ms"), "{}", e[1]);
    assert!(!e.iter().any(|l| l.contains("stack traceback")), "{e:?}");
}

#[test]
fn stopping_restores_remembered_parameters() {
    let host = MockHost::new();
    host.set_param("A", OscValue::Bool(false));
    let h = Harness::start_with(
        r##"on("player_joined", function(p) param_script({ "#A=true", "@sleep 2000" }) end)"##,
        host,
        Limits::default(),
    );
    h.emit(joined("a", "usr_a"));
    assert!(wait_for(Duration::from_secs(2), || h.host.sends().len() == 1));
    h.runner.stop();
    assert_eq!(h.outcome(), Some(Outcome::Stopped));
    assert_eq!(h.host.sends(), ["A=true", "A=false"]);
}

#[test]
fn alerts_are_raised_updated_and_cleared() {
    let h = Harness::start(
        r##"
        alert("sign_in", "Signed out")
        alert("sign_in", "Signed out")
        alert("other", "x")
        on("player_joined", function(p)
            alert("sign_in", "  Still signed out  ")
            clear_alert("other")
            alert("never_raised", nil)
            local ok, err = pcall(alert, "", "no key")
            log(`empty key: {err}`)
            for i = 1, 6 do alert("k" .. i, "t") end
            alert(string.rep("a", 64), string.rep("é", 400))
            ok, err = pcall(alert, "k8", "t")
            log(`ninth: {err}`)
        end)
        "##,
    );
    let keys = |h: &Harness| h.runner.alerts().into_iter().map(|a| (a.key, a.text)).collect::<Vec<_>>();
    assert_eq!(keys(&h), [("other".into(), "x".into()), ("sign_in".into(), "Signed out".into())]);
    assert_eq!(h.logs().iter().filter(|l| *l == "alert: Signed out").count(), 1, "unchanged text isn't logged again");
    let first = h.runner.alerts()[1].clone();
    assert_eq!(first.file, "test.lua");

    h.host.advance(5000);
    h.emit(joined("a", "usr_a"));
    assert!(h.wait_log("ninth:"), "{:?} {:?}", h.logs(), h.errors());
    assert!(h.has_log("alert(): the key must be 1–64 characters"), "{:?}", h.logs());
    assert!(h.has_log("alert(): at most 8 alerts at a time"), "{:?}", h.logs());
    assert!(h.has_log("alert cleared: x"));
    assert!(!h.has_log("never_raised"));
    let alerts = h.runner.alerts();
    let sign_in = alerts.iter().find(|a| a.key == "sign_in").unwrap();
    assert_eq!((sign_in.text.as_str(), sign_in.since_ms), ("Still signed out", first.since_ms));
    assert!(alerts.iter().all(|a| a.text.chars().count() <= 300));
    assert_eq!(alerts.len(), 8);

    h.runner.stop();
    assert!(h.runner.alerts().is_empty());
}
