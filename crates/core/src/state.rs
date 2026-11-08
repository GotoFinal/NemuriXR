// A snapshot of live runtime state the overlay/core publishes to the desktop
// app over IPC (read-only from the desktop's perspective). Distinct from
// `Config`, which is the persisted settings both sides edit.
use serde::{Deserialize, Serialize};

use crate::config::ReplyTarget;
use crate::perf::PerfApplied;

/// The sleep state machine: Awake → Prepare → Sleep (and back to Awake).
/// Each phase has its own brightness/fan + OSC automations.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepPhase {
    #[default]
    Awake,
    Prepare,
    Sleep,
}

impl SleepPhase {
    /// True when sleep mode is "on" (preparing or asleep) — used by the
    /// "only when sleep mode is enabled" automation conditions.
    pub fn is_active(self) -> bool {
        self != SleepPhase::Awake
    }
}

/// How a sleep transition was triggered — lets automations (e.g. the auto-sleep
/// safety net) act only when you fell asleep on your own, not on a manual toggle.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepTrigger {
    #[default]
    Manual,
    Schedule,
    Detection,
}

/// Which way you're physically lying, for the VRChat sleeping-pose automation.
/// `Upright` means "not in a lying pose" (no avatar pose sent).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepPosition {
    #[default]
    Upright,
    Back,
    Front,
    Left,
    Right,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    /// Current sleep phase.
    pub sleep_phase: SleepPhase,
    /// Players in your current VRChat world (includes you), 0 if not in a world.
    pub player_count: u32,
    /// Current VRChat world/instance name, if in one.
    pub vrchat_world: Option<String>,
    /// Current VRChat status (API value, e.g. "ask me"), if known — as last
    /// seen at sign-in, in a status update we sent, or from the pipeline.
    pub vrchat_status: Option<String>,
    /// Current VRChat status description, if known.
    pub vrchat_status_description: Option<String>,
    /// Which brightness backend is in use ("Bigscreen Beyond", "libmonado", or none).
    pub brightness_backend: Option<String>,
    /// Resolved VRChat OSC target (host:port) when discovered, else None.
    pub osc_target: Option<String>,
    /// The audio output device last controlled by an automation (for the UI).
    pub audio_target: Option<String>,
    /// Latest transient notice text (auto-accept, status change, …) for the
    /// in-headset toast. Paired with `notice_seq` so the overlay only shows each
    /// notice once.
    pub notice: Option<String>,
    /// Bumped every time `notice` is set; the overlay toasts when it changes.
    pub notice_seq: u64,
    /// True while the wake-up alarm is ringing — the overlay and desktop show a
    /// big Stop button while this is set.
    pub alarm_active: bool,
    /// True while the in-headset overlay/core is running and serving IPC.
    pub overlay_running: bool,
    /// Per-phase performance (vrctl): what's currently applied, and the last
    /// problem running vrctl, if any.
    pub performance: PerformanceState,
    /// Automatic replies / accepts that went out WITHOUT their message because
    /// the slot no longer said the configured text and couldn't be repaired
    /// (one per reply type; cleared by its next reply with the message, a
    /// check that finds a slot for it, or signing out).
    pub vrchat_reply_warnings: Vec<ReplyWarning>,
}

/// Why an automatic reply went out without its message (see
/// `State::vrchat_reply_warnings`).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ReplyWarning {
    pub target: ReplyTarget,
    /// What happened, for the UI.
    pub message: String,
    /// When it happened (Unix seconds).
    pub at: u64,
    /// When a slot of that type can next be edited (Unix seconds), if known.
    pub slot_free_at: Option<u64>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceState {
    /// The values NemuriXR last set through vrctl (`None` = not changed by us).
    pub applied: PerfApplied,
    /// The last vrctl failure (missing binary, non-zero exit, timeout), if any.
    /// Cleared by the next fully successful apply.
    pub error: Option<String>,
}
