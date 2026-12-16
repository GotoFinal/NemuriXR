// The overlay's link to the desktop-hosted engine. A background thread keeps a
// Unix-socket connection, caches the latest config/state, and ships commands —
// so the 90 Hz render loop never blocks on IPC. When the desktop app isn't
// running it simply reports `connected = false` and retries.
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nemurixr_core::config::Sensitivity;
use nemurixr_core::ipc::{Client, QuickSet};
use nemurixr_core::tracking_guard::{Command as GuardCommand, DeviceMode as GuardDeviceMode, RecordingAction};
use nemurixr_core::{Config, SleepPhase, SleepPosition, SleepTrigger, State};

/// The sleep-detection settings the overlay needs each frame.
pub struct Detection {
    pub enabled: bool,
    pub always: bool,
    pub start: String,
    pub end: String,
    pub sensitivity: Sensitivity,
    pub minutes: u32,
    /// Calibrated sleep poses (head-local gravity vectors); empty = uncalibrated.
    pub poses: Vec<[f32; 3]>,
    pub pose_tolerance: u32,
}

enum Cmd {
    SetPhase(SleepPhase, SleepTrigger),
    SetConfig(Config),
    ApplyProfile(usize),
    SetSleepingPosition(SleepPosition),
    StopAlarm,
    SetQuick(QuickSet),
    TrackingGuard(GuardCommand),
    TrackingGuardDevice(String, GuardDeviceMode),
    TrackingGuardRecording(RecordingAction),
    UserActive,
}

struct LinkState {
    connected: bool,
    config: Config,
    state: State,
}

pub struct EngineLink {
    shared: Arc<Mutex<LinkState>>,
    tx: Sender<Cmd>,
}

impl EngineLink {
    pub fn spawn() -> Self {
        let shared = Arc::new(Mutex::new(LinkState { connected: false, config: Config::load(), state: State::default() }));
        let (tx, rx) = channel::<Cmd>();
        let sh = shared.clone();
        std::thread::spawn(move || worker(sh, rx));
        EngineLink { shared, tx }
    }

    pub fn connected(&self) -> bool {
        self.shared.lock().unwrap().connected
    }

    pub fn state(&self) -> State {
        self.shared.lock().unwrap().state.clone()
    }

    pub fn config(&self) -> Config {
        self.shared.lock().unwrap().config.clone()
    }

    pub fn block_game_input(&self) -> bool {
        self.shared.lock().unwrap().config.block_game_input
    }

    /// True when the overlay should report the lying position — either the
    /// continuous sleeping-pose feature is on, or the safety net may pose you.
    pub fn report_position(&self) -> bool {
        let g = self.shared.lock().unwrap();
        g.config.vrchat.sleeping_pose.enabled || (g.config.safety_net.enabled && g.config.safety_net.pose)
    }

    /// Report the current lying position to the engine (it sends the avatar OSC).
    pub fn set_sleeping_position(&self, position: SleepPosition) {
        let _ = self.tx.send(Cmd::SetSleepingPosition(position));
    }

    /// Ask the engine to stop the ringing wake-up alarm. Reflects locally at once
    /// so the Stop button disappears without waiting for the next state poll.
    pub fn stop_alarm(&self) {
        self.shared.lock().unwrap().state.alarm_active = false;
        let _ = self.tx.send(Cmd::StopAlarm);
    }

    /// Set brightness / fan / color temperature from the Headset page. Shown
    /// locally at once; the engine validates and applies it (throttled).
    pub fn set_quick(&self, values: QuickSet) {
        {
            let mut g = self.shared.lock().unwrap();
            let q = &mut g.state.quick;
            if let Some(b) = values.brightness {
                q.brightness = b;
            }
            if let Some(f) = values.fan {
                q.fan = f;
            }
            if let Some(k) = values.color_temperature {
                q.color_temperature = k;
            }
        }
        let _ = self.tx.send(Cmd::SetQuick(values));
    }

    pub fn detection(&self) -> Detection {
        let g = self.shared.lock().unwrap();
        let s = &g.config.sleep;
        Detection {
            enabled: s.detection_enabled,
            always: s.detection_always,
            start: s.detect_start.clone(),
            end: s.detect_end.clone(),
            sensitivity: s.detection_sensitivity,
            minutes: s.detection_minutes,
            poses: s.detection_poses.iter().map(|p| p.gravity).collect(),
            pose_tolerance: s.detection_pose_tolerance,
        }
    }

    /// Tracking guard: record again, calibrate, or stop calibrating.
    pub fn tracking_guard(&self, command: GuardCommand) {
        let _ = self.tx.send(Cmd::TrackingGuard(command));
    }

    /// Tracking guard: play one device's recording always, never, or as the
    /// guard decides, for the rest of this sleep.
    pub fn tracking_guard_device(&self, serial: String, mode: GuardDeviceMode) {
        let _ = self.tx.send(Cmd::TrackingGuardDevice(serial, mode));
    }

    /// Tracking guard: save, play or stop a recording.
    pub fn tracking_guard_recording(&self, action: RecordingAction) {
        let _ = self.tx.send(Cmd::TrackingGuardRecording(action));
    }

    /// Tell the engine the user is doing something on purpose (a button, the
    /// open menu), so the tracking guard gives every device back.
    pub fn user_active(&self) {
        let _ = self.tx.send(Cmd::UserActive);
    }

    /// Optimistically reflect the change locally, then queue it for the engine.
    pub fn set_phase(&self, phase: SleepPhase, trigger: SleepTrigger) {
        self.shared.lock().unwrap().state.sleep_phase = phase;
        let _ = self.tx.send(Cmd::SetPhase(phase, trigger));
    }

    /// Submit the overlay's edits (feature switches, sleep-pose calibration).
    /// The engine only takes the fields the overlay is allowed to change.
    pub fn set_config(&self, config: Config) {
        self.shared.lock().unwrap().config = config.clone();
        let _ = self.tx.send(Cmd::SetConfig(config));
    }

    /// Switch to night profile `i`: reflected locally at once, applied by the
    /// engine from its own stored copy of the profile.
    pub fn apply_profile(&self, i: usize) {
        self.shared.lock().unwrap().config.apply_profile(i);
        let _ = self.tx.send(Cmd::ApplyProfile(i));
    }
}

/// Whether the link still works; a refusal from the engine is only logged.
fn refusal_logged(r: anyhow::Result<Result<(), String>>) -> bool {
    match r {
        Ok(Ok(())) => true,
        Ok(Err(why)) => {
            log::warn!("tracking guard: {why}");
            true
        }
        Err(_) => false,
    }
}

fn worker(shared: Arc<Mutex<LinkState>>, rx: Receiver<Cmd>) {
    let mut last_err: Option<String> = None;
    loop {
        let result = Client::connect().and_then(|mut c| {
            // The engine closes connections it doesn't trust right after the
            // accept, so only count as connected once a request succeeds.
            let cfg = c.get_config()?;
            Ok((c, cfg))
        });
        match result {
            Ok((mut c, cfg)) => {
                last_err = None;
                {
                    let mut g = shared.lock().unwrap();
                    g.config = cfg;
                    g.connected = true;
                }
                pump(&mut c, &shared, &rx);
                shared.lock().unwrap().connected = false;
            }
            Err(e) => {
                shared.lock().unwrap().connected = false;
                let msg = e.to_string();
                if last_err.as_deref() != Some(msg.as_str()) {
                    log::info!("desktop engine not reachable: {msg}");
                    last_err = Some(msg);
                }
            }
        }
        // Never spin: back off before reconnecting.
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Poll state + flush commands until the connection drops. Commands go out as
/// soon as they're queued (a slider drag shouldn't wait for the next poll);
/// queued quick-control changes are folded into one request.
fn pump(c: &mut Client, shared: &Arc<Mutex<LinkState>>, rx: &Receiver<Cmd>) {
    let mut next_poll = Instant::now();
    let mut woke: Option<Cmd> = None;
    loop {
        let mut quick: Option<QuickSet> = None;
        for cmd in woke.take().into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
            if let Cmd::SetQuick(v) = cmd {
                quick.get_or_insert_with(QuickSet::default).merge(v);
                continue;
            }
            // Keep the order: anything queued before this goes first.
            if let Some(v) = quick.take() {
                if !send_quick(c, v) {
                    return;
                }
            }
            if !send_cmd(c, cmd) {
                return;
            }
        }
        if let Some(v) = quick {
            if !send_quick(c, v) {
                return;
            }
        }
        if Instant::now() >= next_poll {
            match c.get_state() {
                Ok(st) => shared.lock().unwrap().state = st,
                Err(_) => return,
            }
            if let Ok(cfg) = c.get_config() {
                shared.lock().unwrap().config = cfg;
            }
            next_poll = Instant::now() + Duration::from_millis(200);
        }
        // Sleep until the next poll, waking early for a command.
        match rx.recv_timeout(next_poll.saturating_duration_since(Instant::now())) {
            Ok(cmd) => woke = Some(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Send one command; false when the connection broke.
fn send_cmd(c: &mut Client, cmd: Cmd) -> bool {
    let r = match cmd {
        Cmd::SetPhase(p, t) => c.set_phase(p, t),
        Cmd::SetConfig(cfg) => c.set_config(cfg),
        Cmd::ApplyProfile(i) => c.apply_profile(i),
        Cmd::SetSleepingPosition(pos) => c.set_sleeping_position(pos),
        Cmd::StopAlarm => c.stop_alarm(),
        Cmd::UserActive => c.user_active(),
        Cmd::SetQuick(v) => return send_quick(c, v),
        // A refusal (not asleep, no Monado that can do it) is only logged.
        Cmd::TrackingGuard(command) => return refusal_logged(c.tracking_guard(command)),
        Cmd::TrackingGuardDevice(serial, mode) => return refusal_logged(c.tracking_guard_device(serial, mode)),
        Cmd::TrackingGuardRecording(action) => return refusal_logged(c.tracking_guard_recording(action)),
    };
    r.is_ok()
}

/// Send a quick-controls change. A refusal (out of range, no backend) is only
/// logged — the link stays up; false only when the connection broke.
fn send_quick(c: &mut Client, v: QuickSet) -> bool {
    match c.set_quick(v) {
        Ok(Ok(())) => true,
        Ok(Err(message)) => {
            log::warn!("quick controls refused: {message}");
            true
        }
        Err(_) => false,
    }
}
