// Parameter lists (`param_script`): a small line-based syntax for setting
// avatar parameters in sequence.
//
//   name=value    set avatar parameter `name` (value defaults to 1); the value
//                 is converted to the parameter's real type — for a bool only
//                 `true`, `1` and `1.0` are true
//   #name=value   the same, but first remember the parameter's current value
//                 and put it back 100 ms after the whole list has run
//   @sleep <ms>   wait
//
// A parameter the current avatar doesn't have is skipped (and logged).
// A malformed line (`@sleep x`, an empty line, `=1`) is reported and skipped;
// the valid lines still run, in order.
//
// When a newer run cancels this one, the remaining lines are skipped but the
// remembered `#` values are still restored (after the 100 ms; a cancel that
// arrives during those 100 ms still ends the run afterwards), so a "pulse"
// parameter is never left stuck on.
use crate::value::{from_param_str, OscValue, ParamType};
use crate::Interrupt;

/// Wait after the last line before restoring the `#` parameters.
pub const ROLLBACK_DELAY_MS: u64 = 100;
/// Longest single `@sleep`.
pub const MAX_SLEEP_MS: u64 = 10 * 60 * 1000;
/// Most lines in one list.
pub const MAX_LINES: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Sleep(u64),
    Set { name: String, value: String, rollback: bool },
}

/// Parse one line (see the module docs).
pub fn parse_line(raw: &str) -> Result<Line, String> {
    // Leading/trailing blanks (an indented multi-line string) don't matter.
    let line = raw.trim();
    if let Some(rest) = line.strip_prefix("@sleep") {
        let ms: u64 = rest.trim().parse().map_err(|_| format!("bad sleep line {raw:?} (expected `@sleep <ms>`)"))?;
        if ms > MAX_SLEEP_MS {
            return Err(format!("sleep too long in {raw:?} (max {MAX_SLEEP_MS} ms)"));
        }
        return Ok(Line::Sleep(ms));
    }
    let (rollback, body) = match line.strip_prefix('#') {
        Some(b) => (true, b),
        None => (false, line),
    };
    // Split once on '=', trim both sides; an empty value means "1".
    let (name, value) = match body.split_once('=') {
        Some((n, v)) => (n.trim(), v.trim()),
        None => (body.trim(), ""),
    };
    if name.is_empty() {
        return Err(format!("missing parameter name in {raw:?}"));
    }
    let value = if value.is_empty() { "1" } else { value };
    Ok(Line::Set { name: name.to_string(), value: value.to_string(), rollback })
}

/// A line that couldn't be parsed (and is skipped).
#[derive(Clone, Debug, PartialEq)]
pub struct BadLine {
    /// 1-based.
    pub line: usize,
    pub text: String,
    pub error: String,
}

/// Parse a whole list: the valid lines (in order) and the malformed ones.
/// Lines past `MAX_LINES` are reported as one bad entry and not run.
pub fn parse_lines<S: AsRef<str>>(lines: &[S]) -> (Vec<Line>, Vec<BadLine>) {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for (i, l) in lines.iter().take(MAX_LINES).enumerate() {
        match parse_line(l.as_ref()) {
            Ok(line) => ok.push(line),
            Err(error) => bad.push(BadLine { line: i + 1, text: l.as_ref().to_string(), error }),
        }
    }
    if lines.len() > MAX_LINES {
        bad.push(BadLine {
            line: MAX_LINES + 1,
            text: format!("… {} more lines", lines.len() - MAX_LINES),
            error: format!("too many lines (max {MAX_LINES}); the rest are ignored"),
        });
    }
    (ok, bad)
}

/// What running a list needs from the host.
pub trait ParamOps {
    /// The parameter's type and current value, `None` if the avatar lacks it.
    fn lookup(&mut self, name: &str) -> Option<(ParamType, OscValue)>;
    fn send(&mut self, name: &str, value: OscValue);
    /// A wait that a newer run (or stopping the script) may interrupt.
    fn wait(&mut self, ms: u64) -> Result<(), Interrupt>;
    /// The restore wait: always lasts `ms` (so the restore always happens),
    /// but reports an interruption that arrived meanwhile.
    fn wait_restore(&mut self, ms: u64) -> Result<(), Interrupt>;
    /// Has this run been cancelled / the script stopped?
    fn check(&mut self) -> Result<(), Interrupt>;
    fn log(&mut self, msg: String);
}

/// Run a parsed list. Returns how many parameters were set (restores not
/// counted), or the interruption — after restoring the `#` parameters.
pub fn execute(lines: &[Line], ops: &mut dyn ParamOps) -> Result<usize, Interrupt> {
    let mut restore: Vec<(String, OscValue)> = Vec::new();
    let mut sent = 0usize;
    let mut outcome = Ok(());
    for line in lines {
        if let Err(e) = ops.check() {
            outcome = Err(e);
            break;
        }
        match line {
            Line::Sleep(ms) => {
                if let Err(e) = ops.wait(*ms) {
                    outcome = Err(e);
                    break;
                }
            }
            Line::Set { name, value, rollback } => {
                let Some((ty, current)) = ops.lookup(name) else {
                    ops.log(format!("param_script: {name} not found on this avatar, skipped"));
                    continue;
                };
                if *rollback && !restore.iter().any(|(n, _)| n == name) {
                    restore.push((name.clone(), current));
                }
                let v = from_param_str(value, ty);
                ops.log(format!("param_script: {name} = {v} ({ty})"));
                ops.send(name, v);
                sent += 1;
            }
        }
    }
    if !restore.is_empty() {
        let waited = ops.wait_restore(ROLLBACK_DELAY_MS);
        for (name, v) in restore {
            ops.log(format!("param_script: restore {name} = {v}"));
            ops.send(&name, v);
        }
        outcome = outcome.and(waited);
    }
    outcome.map(|_| sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    #[test]
    fn parses_list_lines() {
        assert_eq!(parse_line("Flag=true"), Ok(Line::Set { name: "Flag".into(), value: "true".into(), rollback: false }));
        assert_eq!(parse_line("#Pulse=false"), Ok(Line::Set { name: "Pulse".into(), value: "false".into(), rollback: true }));
        assert_eq!(parse_line("Toggle"), Ok(Line::Set { name: "Toggle".into(), value: "1".into(), rollback: false }), "value defaults to 1");
        assert_eq!(parse_line("#Toggle"), Ok(Line::Set { name: "Toggle".into(), value: "1".into(), rollback: true }));
        assert_eq!(parse_line(" Go/Stationary = 0 "), Ok(Line::Set { name: "Go/Stationary".into(), value: "0".into(), rollback: false }), "entries are trimmed");
        assert_eq!(parse_line("X="), Ok(Line::Set { name: "X".into(), value: "1".into(), rollback: false }), "empty value = 1");
        assert_eq!(parse_line("a=b=c"), Ok(Line::Set { name: "a".into(), value: "b=c".into(), rollback: false }), "split once");
        assert_eq!(parse_line("@sleep 100"), Ok(Line::Sleep(100)));
        assert_eq!(parse_line("@sleep  250 "), Ok(Line::Sleep(250)));
        assert_eq!(parse_line("   @sleep 5"), Ok(Line::Sleep(5)), "indented");
        assert_eq!(parse_line("\t#P=1"), Ok(Line::Set { name: "P".into(), value: "1".into(), rollback: true }), "indented");
        assert!(parse_line("   ").is_err());
        assert!(parse_line("@sleep").is_err());
        assert!(parse_line("@sleep x").is_err());
        assert!(parse_line("@sleep 99999999999").is_err());
        assert!(parse_line("").is_err());
        assert!(parse_line("#").is_err());
        assert!(parse_line("=1").is_err());
    }

    #[test]
    fn malformed_lines_are_reported_and_the_rest_kept() {
        let (ok, bad) = parse_lines(&["a=1", "@sleep nope", "", "#b", "=2", "@sleep 5"]);
        assert_eq!(
            ok,
            vec![
                Line::Set { name: "a".into(), value: "1".into(), rollback: false },
                Line::Set { name: "b".into(), value: "1".into(), rollback: true },
                Line::Sleep(5),
            ]
        );
        assert_eq!(bad.iter().map(|b| (b.line, b.text.as_str())).collect::<Vec<_>>(), [(2, "@sleep nope"), (3, ""), (5, "=2")]);
        assert!(bad[0].error.contains("@sleep <ms>"), "{}", bad[0].error);

        let long: Vec<String> = (0..MAX_LINES + 3).map(|i| format!("p{i}=1")).collect();
        let (ok, bad) = parse_lines(&long);
        assert_eq!(ok.len(), MAX_LINES);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].line, MAX_LINES + 1);
    }

    fn parse_lines_ok(lines: &[&str]) -> Vec<Line> {
        let (ok, bad) = parse_lines(lines);
        assert!(bad.is_empty(), "{bad:?}");
        ok
    }

    /// Records sends with timestamps; waits really sleep.
    struct Rec {
        params: HashMap<String, (ParamType, OscValue)>,
        sent: Vec<(Instant, String, OscValue)>,
        cancel_after_waits: Option<usize>,
        waits: usize,
    }
    impl Rec {
        fn new(params: &[(&str, OscValue)]) -> Self {
            Rec {
                params: params.iter().map(|(n, v)| (n.to_string(), (v.param_type(), *v))).collect(),
                sent: Vec::new(),
                cancel_after_waits: None,
                waits: 0,
            }
        }
        fn names(&self) -> Vec<String> {
            self.sent.iter().map(|(_, n, v)| format!("{n}={v}")).collect()
        }
    }
    impl ParamOps for Rec {
        fn lookup(&mut self, name: &str) -> Option<(ParamType, OscValue)> {
            self.params.get(name).copied()
        }
        fn send(&mut self, name: &str, value: OscValue) {
            if let Some(p) = self.params.get_mut(name) {
                p.1 = value;
            }
            self.sent.push((Instant::now(), name.to_string(), value));
        }
        fn wait(&mut self, ms: u64) -> Result<(), Interrupt> {
            self.waits += 1;
            std::thread::sleep(Duration::from_millis(ms));
            if self.cancel_after_waits.is_some_and(|n| self.waits >= n) {
                return Err(Interrupt::Cancelled);
            }
            Ok(())
        }
        fn wait_restore(&mut self, ms: u64) -> Result<(), Interrupt> {
            std::thread::sleep(Duration::from_millis(ms));
            Ok(())
        }
        fn check(&mut self) -> Result<(), Interrupt> {
            Ok(())
        }
        fn log(&mut self, _msg: String) {}
    }

    #[test]
    fn sets_with_types_skips_missing_and_restores_after_100ms() {
        let mut rec = Rec::new(&[
            ("Pulse", OscValue::Bool(false)),
            ("Shown", OscValue::Bool(true)),
            ("Stage", OscValue::Int(3)),
            ("Blend", OscValue::Float(0.5)),
        ]);
        let lines = parse_lines_ok(&[
            "#Pulse=true",
            "#Shown=false",
            "#Missing=true",
            "Stage=0",
            "Blend=1",
            "#Pulse=false", // second '#' of the same name keeps the first value
        ]);
        let start = Instant::now();
        let n = execute(&lines, &mut rec).unwrap();
        assert_eq!(n, 5);
        assert_eq!(
            rec.names(),
            [
                "Pulse=true",
                "Shown=false",
                "Stage=0",
                "Blend=1",
                "Pulse=false",
                "Pulse=false", // restored to the value before the list
                "Shown=true",
            ]
        );
        let last_set = rec.sent[4].0;
        let first_restore = rec.sent[5].0;
        assert!(first_restore.duration_since(last_set) >= Duration::from_millis(ROLLBACK_DELAY_MS), "restore waits 100 ms");
        assert!(start.elapsed() < Duration::from_millis(ROLLBACK_DELAY_MS + 200));
    }

    #[test]
    fn no_restore_list_means_no_delay() {
        let mut rec = Rec::new(&[("A", OscValue::Int(0))]);
        let start = Instant::now();
        execute(&parse_lines_ok(&["A=5"]), &mut rec).unwrap();
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(rec.names(), ["A=5"]);
    }

    #[test]
    fn sleep_lines_wait() {
        let mut rec = Rec::new(&[("A", OscValue::Int(0))]);
        execute(&parse_lines_ok(&["A=1", "@sleep 60", "A=2"]), &mut rec).unwrap();
        let gap = rec.sent[1].0.duration_since(rec.sent[0].0);
        assert!(gap >= Duration::from_millis(60), "{gap:?}");
    }

    #[test]
    fn cancel_skips_the_rest_but_still_restores() {
        let mut rec = Rec::new(&[("A", OscValue::Bool(false)), ("B", OscValue::Int(0))]);
        rec.cancel_after_waits = Some(1);
        let r = execute(&parse_lines_ok(&["#A=true", "@sleep 10", "B=7"]), &mut rec);
        assert_eq!(r, Err(Interrupt::Cancelled));
        assert_eq!(rec.names(), ["A=true", "A=false"], "B skipped, A restored");
    }
}
