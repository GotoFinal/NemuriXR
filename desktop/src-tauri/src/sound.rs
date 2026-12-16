// Notification sound playback. Plays a file in the background via the first
// available player (pw-play → paplay → ffplay). Bundled default tones are
// embedded and extracted to the cache dir on first use.
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const JOIN_OGG: &[u8] = include_bytes!("../sounds/join.ogg");
const LEAVE_OGG: &[u8] = include_bytes!("../sounds/leave.ogg");
const ALARM_OGG: &[u8] = include_bytes!("../sounds/alarm.ogg");
const GUARD_START_OGG: &[u8] = include_bytes!("../sounds/guard_start.ogg");
const GUARD_DONE_OGG: &[u8] = include_bytes!("../sounds/guard_done.ogg");

fn cache_dir() -> PathBuf {
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}/.cache", std::env::var("HOME").unwrap_or_default()));
    PathBuf::from(base).join("nemurixr")
}

/// Extract a bundled default sound to the cache dir and return its path.
fn default_path(kind: &str) -> PathBuf {
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    let (name, bytes): (&str, &[u8]) = match kind {
        "leave" => ("leave.ogg", LEAVE_OGG),
        "alarm" => ("alarm.ogg", ALARM_OGG),
        "guard_start" => ("guard_start.ogg", GUARD_START_OGG),
        "guard_done" => ("guard_done.ogg", GUARD_DONE_OGG),
        _ => ("join.ogg", JOIN_OGG),
    };
    let path = dir.join(name);
    if !path.exists() {
        let _ = std::fs::write(&path, bytes);
    }
    path
}

/// Spawn a background player for `path`, returning its child handle. Tries the
/// available players in order (pw-play → paplay → ffplay).
fn spawn_player(path: &Path) -> Option<Child> {
    spawn_player_at(path, None)
}

/// Like `spawn_player`, at `volume` (0–1) of the stream's full volume if given.
fn spawn_player_at(path: &Path, volume: Option<f32>) -> Option<Child> {
    let p = path.to_string_lossy().to_string();
    let v = volume.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 });
    let players: [(&str, Vec<String>); 3] = [
        ("pw-play", v.map(|v| vec![format!("--volume={v:.3}")]).unwrap_or_default()),
        ("paplay", v.map(|v| vec![format!("--volume={}", (v * 65536.0).round() as u32)]).unwrap_or_default()),
        (
            "ffplay",
            ["-nodisp", "-autoexit", "-loglevel", "quiet"]
                .iter()
                .map(|s| s.to_string())
                .chain(v.into_iter().flat_map(|v| ["-volume".to_string(), ((v * 100.0).round() as u32).to_string()]))
                .collect(),
        ),
    ];
    for (bin, args) in players {
        if let Ok(child) = Command::new(bin)
            .args(&args)
            .arg(&p)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            return Some(child);
        }
    }
    log::warn!("no audio player (pw-play/paplay/ffplay) found to play {p}");
    None
}

/// Play a sound file once in the background (non-blocking).
pub fn play_file(path: &Path) {
    let _ = spawn_player(path);
}

/// A looping wake-up alarm. A background thread replays the sound on repeat
/// (like a real alarm clock) until `stop()` is called or the handle is dropped.
pub struct Alarm {
    stop: Arc<AtomicBool>,
}

impl Alarm {
    /// Start ringing. `custom` is an optional sound-file path ("" = default chime).
    pub fn start(custom: &str) -> Alarm {
        let path = if !custom.is_empty() && Path::new(custom).exists() {
            PathBuf::from(custom)
        } else {
            default_path("alarm")
        };
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        std::thread::spawn(move || ring_loop(&path, &flag));
        Alarm { stop }
    }

    /// Stop ringing (idempotent).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Alarm {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Replay `path` until `stop` is set, cutting the current playthrough short the
/// moment we're asked to stop. A short gap between rings keeps it an alarm, not
/// a continuous drone.
fn ring_loop(path: &Path, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        let mut child = match spawn_player(path) {
            Some(c) => c,
            None => return, // no audio player available — give up quietly
        };
        loop {
            if stop.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            match child.try_wait() {
                Ok(Some(_)) => break, // finished — loop round to replay
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => return,
            }
        }
        // ~0.6s breather, but stay responsive to stop.
        for _ in 0..6 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Play a bundled sound once at `volume` (0–1), in the background. `kind` is
/// "guard_start" or "guard_done" (or any other bundled sound).
pub fn play_bundled(kind: &str, volume: f32) {
    let _ = spawn_player_at(&default_path(kind), Some(volume));
}

/// Play a notification: a custom file if set + present, else the bundled default.
/// `kind` is "join" or "leave".
pub fn play_notification(kind: &str, custom: &str) {
    let path = if !custom.is_empty() && Path::new(custom).exists() {
        PathBuf::from(custom)
    } else {
        default_path(kind)
    };
    play_file(&path);
}
