// What the automations did (replies sent, sleep phases, devices turned off…),
// for the Activity page. Kept on disk as JSON lines so a night's events are
// still there after a restart.
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Entries kept in memory and on disk.
const KEEP: usize = 1000;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Sleep,
    Vrchat,
    Devices,
    TrackingGuard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    /// Unix seconds.
    pub at: u64,
    pub category: Category,
    pub level: Level,
    pub text: String,
}

pub struct Activity {
    entries: VecDeque<Entry>,
    next_seq: u64,
    /// `None`: memory only (no data directory, or in tests).
    path: Option<PathBuf>,
    /// Lines appended since the file last held exactly `entries`.
    appended: usize,
}

pub fn default_path() -> Option<PathBuf> {
    xdg::BaseDirectories::with_prefix("nemurixr").ok()?.place_data_file("activity.jsonl").ok()
}

impl Activity {
    pub fn load(path: Option<PathBuf>) -> Self {
        let mut entries = VecDeque::new();
        let mut lines = 0;
        if let Some(file) = path.as_ref().and_then(|p| File::open(p).ok()) {
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                lines += 1;
                if let Ok(entry) = serde_json::from_str::<Entry>(&line) {
                    entries.push_back(entry);
                }
            }
        }
        while entries.len() > KEEP {
            entries.pop_front();
        }
        let next_seq = entries.back().map_or(1, |e| e.seq + 1);
        let mut activity = Activity { entries, next_seq, path, appended: 0 };
        if lines > activity.entries.len() {
            activity.rewrite();
        }
        activity
    }

    pub fn record(&mut self, category: Category, level: Level, text: String) {
        self.push(unix_now(), category, level, text);
    }

    fn push(&mut self, at: u64, category: Category, level: Level, text: String) {
        let entry = Entry { seq: self.next_seq, at, category, level, text };
        self.next_seq += 1;
        if let Some(path) = &self.path {
            let line = serde_json::to_string(&entry).unwrap_or_default();
            let written = OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| writeln!(f, "{line}"));
            if let Err(e) = written {
                log::warn!("activity: couldn't write {}: {e}", path.display());
            }
        }
        self.entries.push_back(entry);
        self.appended += 1;
        if self.entries.len() > KEEP {
            self.entries.pop_front();
        }
        if self.appended >= KEEP {
            self.rewrite();
        }
    }

    /// Entries after `seq`, oldest first.
    pub fn since(&self, seq: u64) -> Vec<Entry> {
        let start = self.entries.partition_point(|e| e.seq <= seq);
        self.entries.range(start..).cloned().collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.rewrite();
    }

    fn rewrite(&mut self) {
        self.appended = 0;
        let Some(path) = &self.path else { return };
        let mut text = String::new();
        for entry in &self.entries {
            text.push_str(&serde_json::to_string(entry).unwrap_or_default());
            text.push('\n');
        }
        if let Err(e) = std::fs::write(path, text) {
            log::warn!("activity: couldn't write {}: {e}", path.display());
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[tauri::command]
pub fn activity_log(engine: tauri::State<crate::Shared>, since: u64) -> Vec<Entry> {
    engine.lock().unwrap().activity.since(since)
}

#[tauri::command]
pub fn activity_clear(engine: tauri::State<crate::Shared>) {
    engine.lock().unwrap().activity.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nemurixr-activity-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("activity.jsonl");
        let _ = std::fs::remove_file(&path);
        path
    }

    fn texts(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn entries_survive_a_restart_and_keep_counting() {
        let path = temp_path("restart");
        let mut a = Activity::load(Some(path.clone()));
        a.record(Category::Vrchat, Level::Info, "Replied to Alice's invite".into());
        a.record(Category::Sleep, Level::Info, "Awake → Sleep".into());

        let mut b = Activity::load(Some(path.clone()));
        assert_eq!(texts(&b.since(0)), ["Replied to Alice's invite", "Awake → Sleep"]);
        b.record(Category::Vrchat, Level::Warning, "Couldn't reply".into());
        let after = b.since(2);
        assert_eq!(texts(&after), ["Couldn't reply"]);
        assert_eq!(after[0].seq, 3);
        assert_eq!(after[0].level, Level::Warning);
    }

    #[test]
    fn keeps_the_newest_and_the_file_does_not_grow_past_twice_that() {
        let path = temp_path("trim");
        let mut a = Activity::load(Some(path.clone()));
        for i in 0..KEEP * 2 + 10 {
            a.record(Category::Devices, Level::Info, i.to_string());
        }
        let all = a.since(0);
        assert_eq!(all.len(), KEEP);
        assert_eq!(all[0].text, (KEEP + 10).to_string());
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        assert!(lines <= KEEP * 2, "{lines} lines on disk");

        let b = Activity::load(Some(path.clone()));
        assert_eq!(b.since(0), all);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), KEEP);
    }

    #[test]
    fn a_damaged_line_is_skipped() {
        let path = temp_path("damaged");
        let mut a = Activity::load(Some(path.clone()));
        a.record(Category::Sleep, Level::Info, "first".into());
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"seq\":\n").unwrap();
        a.record(Category::Sleep, Level::Info, "second".into());
        assert_eq!(texts(&Activity::load(Some(path)).since(0)), ["first", "second"]);
    }

    #[test]
    fn clear_empties_the_file_but_numbers_go_on() {
        let path = temp_path("clear");
        let mut a = Activity::load(Some(path.clone()));
        a.record(Category::Sleep, Level::Info, "old".into());
        a.clear();
        assert!(a.since(0).is_empty());
        assert!(Activity::load(Some(path.clone())).since(0).is_empty());
        a.record(Category::Sleep, Level::Info, "new".into());
        assert_eq!(a.since(1)[0].seq, 2);
    }
}
