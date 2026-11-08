// Auto-launch the in-headset overlay. OpenXR/Monado has no SteamVR-style overlay
// manifest, so the always-on desktop app is the launcher: it watches for a
// running Monado session and spawns the overlay (which self-exits when VR ends).
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::Engine;

const POLL: Duration = Duration::from_secs(10);
/// How long the overlay gets to release its input blocks and exit after
/// SIGTERM before it's killed outright.
const STOP_GRACE: Duration = Duration::from_secs(2);

pub type OverlayChild = Arc<Mutex<Option<Child>>>;

/// Development escape hatch: with this set to `1`, the control socket accepts
/// any process running as the same user (e.g. an overlay started by hand from
/// a terminal). Off by default — normally only the overlay this app launched
/// may connect.
pub const IPC_DEV_OVERRIDE_ENV: &str = "NEMURIXR_IPC_ALLOW_ANY_PEER";

pub fn ipc_dev_override() -> bool {
    std::env::var(IPC_DEV_OVERRIDE_ENV).is_ok_and(|v| v == "1")
}

/// True if `pid` is the overlay process we spawned and still own. The child is
/// only reaped (`try_wait`) under this same lock, and an un-reaped PID can't be
/// reused, so a match really is our overlay.
pub fn is_overlay_pid(child: &OverlayChild, pid: i32) -> bool {
    child.lock().unwrap().as_ref().is_some_and(|c| i64::from(c.id()) == i64::from(pid))
}

/// Monado's compositor IPC socket exists iff a Monado VR session is running.
pub(crate) fn monado_present() -> bool {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if Path::new(&format!("{dir}/monado_comp_ipc")).exists() {
            return true;
        }
    }
    Path::new("/tmp/monado_comp_ipc").exists()
}

/// Locate the overlay binary: env override → sidecar next to us → dev target → PATH.
fn overlay_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NEMURI_OVERLAY_BIN") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sidecar = dir.join("nemurixr-overlay");
            if sidecar.exists() {
                return Some(sidecar);
            }
            // dev: desktop/src-tauri/target/<profile>/ → workspace nemurixr/target/<profile>/
            for rel in ["../../../../target/debug/nemurixr-overlay", "../../../../target/release/nemurixr-overlay"] {
                let c = dir.join(rel);
                if c.exists() {
                    return Some(c);
                }
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for d in path.split(':') {
            let c = Path::new(d).join("nemurixr-overlay");
            if c.exists() {
                return Some(c);
            }
        }
    }
    None
}

fn spawn_overlay() -> Option<Child> {
    let bin = overlay_bin()?;
    match Command::new(&bin).spawn() {
        Ok(child) => {
            log::info!("launched overlay: {}", bin.display());
            Some(child)
        }
        Err(e) => {
            log::warn!("failed to launch overlay {}: {e}", bin.display());
            None
        }
    }
}

/// Reap an exited child; true if an overlay is currently running.
fn running(slot: &mut Option<Child>) -> bool {
    match slot {
        Some(child) => match child.try_wait() {
            Ok(None) => true,
            _ => {
                *slot = None;
                false
            }
        },
        None => false,
    }
}

/// Watcher: when Monado is up (and auto-launch enabled), ensure the overlay runs.
pub fn spawn_watcher(engine: Arc<Mutex<Engine>>, child: OverlayChild) {
    std::thread::spawn(move || loop {
        let enabled = engine.lock().unwrap().auto_launch_overlay();
        {
            let mut slot = child.lock().unwrap();
            // Reap an exited overlay every poll, not only while Monado is up,
            // so it can't linger as a zombie while the runtime is stopped.
            let alive = running(&mut slot);
            if enabled && !alive && monado_present() {
                *slot = spawn_overlay();
            }
        }
        std::thread::sleep(POLL);
    });
}

/// Launch the overlay now regardless of Monado (it self-exits if there's no VR
/// runtime). Returns true if it's running afterward.
pub fn launch_now(child: &OverlayChild) -> bool {
    let mut slot = child.lock().unwrap();
    if running(&mut slot) {
        return true;
    }
    *slot = spawn_overlay();
    slot.is_some()
}

/// Stop the overlay (on desktop quit): SIGTERM first so it can release the
/// game-input blocks it set through libmonado (a SIGKILL would skip that and
/// could leave VRChat without controller input), SIGKILL only if it hasn't
/// exited within `STOP_GRACE`. Blocks the caller for at most that long.
pub fn stop(child: &OverlayChild) {
    if let Some(mut c) = child.lock().unwrap().take() {
        terminate(&mut c, STOP_GRACE);
    }
}

fn terminate(c: &mut Child, grace: Duration) {
    if !matches!(c.try_wait(), Ok(None)) {
        return; // already exited (and now reaped)
    }
    // The child is un-reaped, so its PID can't have been reused.
    let Ok(pid) = libc::pid_t::try_from(c.id()) else { return };
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            match c.try_wait() {
                Ok(Some(status)) => {
                    log::info!("overlay exited ({status})");
                    return;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break,
            }
        }
        log::warn!("overlay didn't exit within {grace:?} of SIGTERM; killing it");
    }
    let _ = c.kill();
    let _ = c.wait();
}
