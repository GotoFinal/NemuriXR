// A bounded in-memory log of script output and runtime messages, for the
// Scripts tab's live log pane (also mirrored to the app log).
use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Serialize;

const CAPACITY: usize = 2000;
/// Most lines one `since()` call returns.
const PAGE: usize = 500;
/// Longest line kept (longer ones are cut).
const MAX_LINE: usize = 2000;

#[derive(Clone, Debug, Serialize)]
pub struct LogLine {
    pub seq: u64,
    pub at_ms: i64,
    pub script: String,
    /// "debug" | "info" | "warn" | "error".
    pub level: &'static str,
    pub text: String,
}

#[derive(Default)]
pub struct LogBuffer {
    inner: Mutex<(u64, VecDeque<LogLine>)>,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&self, script: &str, level: &'static str, text: impl Into<String>) {
        let mut text: String = text.into();
        if text.len() > MAX_LINE {
            let mut cut = MAX_LINE;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push('…');
        }
        match level {
            "error" => log::warn!(target: "nemurixr::script", "[{script}] {text}"),
            "warn" => log::warn!(target: "nemurixr::script", "[{script}] {text}"),
            "debug" => log::debug!(target: "nemurixr::script", "[{script}] {text}"),
            _ => log::info!(target: "nemurixr::script", "[{script}] {text}"),
        }
        let mut g = self.inner.lock().unwrap();
        g.0 += 1;
        let seq = g.0;
        g.1.push_back(LogLine { seq, at_ms: crate::wall_ms(), script: script.to_string(), level, text });
        while g.1.len() > CAPACITY {
            g.1.pop_front();
        }
    }

    /// Lines after `seq` (oldest first, at most one page).
    pub fn since(&self, seq: u64) -> Vec<LogLine> {
        let g = self.inner.lock().unwrap();
        g.1.iter().filter(|l| l.seq > seq).take(PAGE).cloned().collect()
    }

    /// Everything currently kept for `script` (tests, diagnostics).
    pub fn lines_for(&self, script: &str) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        g.1.iter().filter(|l| l.script == script).map(|l| l.text.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_and_bounds() {
        let b = LogBuffer::new();
        for i in 0..(CAPACITY + 10) {
            b.push("s", "info", format!("{i}"));
        }
        let all = b.since(0);
        assert_eq!(all.len(), PAGE);
        assert_eq!(all[0].text, "10", "oldest dropped");
        let tail = b.since(all.last().unwrap().seq);
        assert_eq!(tail[0].seq, all.last().unwrap().seq + 1);
        b.push("s", "info", "é".repeat(MAX_LINE));
        assert!(b.since(0).iter().all(|l| l.text.len() <= MAX_LINE + '…'.len_utf8()));
    }
}
