// Mirror of nemurixr-core's serde model (snake_case, enum tags as in Rust).

export type ListMode = "whitelist" | "blacklist";
export type VrcStatus = "join_me" | "active" | "ask_me" | "busy";
export type SleepPhase = "awake" | "prepare" | "sleep";
export type Sensitivity = "low" | "medium" | "high";
export interface SleepPose {
  name: string;
  gravity: [number, number, number];
}

export interface BrightnessLevel {
  brightness: number; // % — Beyond: 10 (darkest)–150 (see HeadsetConfig.beyond); libmonado: 0–100
  fan: number; // 0-100 (Beyond only)
  transition_seconds: number; // fade time into this level
}
export interface BrightnessConfig {
  enabled: boolean;
  on_wake: BrightnessLevel;
  on_prepare: BrightnessLevel;
  on_sleep: BrightnessLevel;
}
export interface AudioLevel {
  set_volume: boolean;
  volume: number; // 0-100
  set_mic: boolean;
  mic_muted: boolean;
}
export interface AudioConfig {
  enabled: boolean;
  on_wake: AudioLevel;
  on_prepare: AudioLevel;
  on_sleep: AudioLevel;
}
export interface SleepConfig {
  schedule_enabled: boolean;
  sleep_at: string; // "HH:MM"
  wake_at: string;
  detection_enabled: boolean;
  detection_always: boolean;
  detect_start: string; // "HH:MM"
  detect_end: string; // "HH:MM"
  detection_sensitivity: Sensitivity;
  detection_minutes: number;
  detection_poses: SleepPose[]; // calibrated sleep poses
  detection_pose_tolerance: number; // degrees
  wake: WakeConfig;
}
export interface WakeConfig {
  enabled: boolean;
  alarm_enabled: boolean;
  alarm_sound: string;
}
/** One phase's GPU power targets; each `null` = don't change it. */
export interface PerformanceLevel {
  render_scale_percent: number | null; // 10–500 %
  fps_divisor: number | null; // 1 = full, 2 = half, 3 = a third
  refresh_hz: number | null; // e.g. 75 or 90
}
export interface PerformanceConfig {
  enabled: boolean;
  vrctl_path: string; // "" = $PATH, then ~/.local/bin/vrctl
  on_wake: PerformanceLevel;
  on_prepare: PerformanceLevel;
  on_sleep: PerformanceLevel;
}
export interface CommandsConfig {
  enabled: boolean;
  on_wake: string;
  on_prepare: string;
  on_sleep: string;
}
export interface AutoAcceptConfig {
  enabled: boolean;
  list_mode: ListMode;
  player_ids: string[];
  only_when_sleep: boolean;
  max_players_enabled: boolean;
  max_players: number;
  invite_message_enabled: boolean;
  invite_message_slot: number; // `message` slot (0–11), preferred
  /** What the invite message on accept should say (normalized); "" = unchecked. */
  invite_message_text: string;
  decline_message_enabled: boolean;
  decline_message_slot: number; // `requestResponse` message slot (0–11), preferred
  /** What the decline should say (normalized); "" = send the slot unchecked. */
  decline_message_text: string;
}
export interface JoinNotifyConfig {
  enabled: boolean;
  join_sound: string;
  leave_sound: string;
  only_when_alone: boolean;
  only_when_sleep: boolean;
  friends_only: boolean;
}
export interface StatusConfig {
  enabled: boolean;
  player_limit: number;
  below_status: VrcStatus;
  at_or_above_status: VrcStatus;
  only_when_sleep: boolean;
}
export type StatusPriority = "sleep_wins" | "player_count_wins";
/** One phase's status target; each `null` = leave it unchanged. */
export interface PhaseStatus {
  status: VrcStatus | null;
  /** ≤ 32 characters; "" clears it. */
  description: string | null;
}
export interface SleepStatusConfig {
  enabled: boolean;
  on_wake: PhaseStatus;
  on_prepare: PhaseStatus;
  on_sleep: PhaseStatus;
  restore_on_wake: boolean;
  priority: StatusPriority;
}
export type ReplyAudience = "everyone" | "whitelist" | "blacklist";
export interface SleepAutoReplyConfig {
  enabled: boolean;
  also_when_preparing: boolean;
  reply_to_invites: boolean;
  invite_reply_slot: number; // `response` message slot (0–11), preferred
  /** What the invite reply should say (normalized); "" = send the slot unchecked. */
  invite_reply_text: string;
  reply_to_requests: boolean;
  request_reply_slot: number; // `requestResponse` message slot (0–11), preferred
  /** What the invite-request reply should say (normalized); "" = unchecked. */
  request_reply_text: string;
  audience: ReplyAudience;
  player_ids: string[];
}
export interface SleepingPoseConfig {
  enabled: boolean;
  preset: string; // "gogo_loco" | "gorone" | "custom"
  lock_feet: boolean;
  on_back: OscMessage[];
  on_front: OscMessage[];
  on_left: OscMessage[];
  on_right: OscMessage[];
  foot_lock: OscMessage[];
  foot_unlock: OscMessage[];
}
export interface VrchatConfig {
  log_dir: string;
  auto_accept: AutoAcceptConfig;
  join_notifications: JoinNotifyConfig;
  status_automations: StatusConfig;
  sleeping_pose: SleepingPoseConfig;
  sleep_status: SleepStatusConfig;
  sleep_auto_reply: SleepAutoReplyConfig;
}
export type OscArg =
  | { kind: "bool"; value: boolean }
  | { kind: "int"; value: number }
  | { kind: "float"; value: number }
  | { kind: "string"; value: string };
export interface OscMessage {
  address: string;
  args: OscArg[];
  delay_ms: number;
}
export interface OscConfig {
  host: string;
  port: number;
  use_oscquery: boolean;
  on_wake: OscMessage[];
  on_prepare: OscMessage[];
  on_sleep: OscMessage[];
}
export interface SafetyNetConfig {
  enabled: boolean;
  pose: boolean;
  pose_skip_if_trackers: boolean;
  pose_override_existing: boolean;
  mute_ingame: boolean;
  mute_device: boolean;
}
export type ProfileIcon = "house" | "users" | "star" | "heart" | "lock" | "moon";
/** Everything a night profile snapshots (see `profiles.ts` for what's left out). */
export interface NightSettings {
  sleep: SleepConfig;
  brightness: BrightnessConfig;
  audio: AudioConfig;
  vrchat: VrchatConfig;
  osc: OscConfig;
  commands: CommandsConfig;
  safety_net: SafetyNetConfig;
  /** Missing/null in profiles saved before Performance existed (they leave it alone). */
  performance?: PerformanceConfig | null;
  /** False in profiles saved before Sleep Status / Sleep Auto-Reply existed
   * (they leave `vrchat.sleep_status` / `vrchat.sleep_auto_reply` alone). */
  includes_sleep_social?: boolean;
}
/** A night profile: a named snapshot of the settings that change night to night. */
export interface NightProfile {
  name: string;
  icon: ProfileIcon;
  settings: NightSettings;
}
/** Bigscreen Beyond limits (OyasumiVR's). */
export interface BeyondSafetyConfig {
  limit_fan_speed: boolean; // fan ≥ 40 %
  limit_brightness: boolean; // brightness ≤ 150 %
  max_brightness: number; // 100–150 (–237 with limit_brightness off)
  overdrive_fan_safety: boolean; // fan held at 100 % above 100 % brightness
}
/** Global (not in night profiles). */
export interface HeadsetConfig {
  /** Live color temperature (K) — owned by the engine; set it with `quickSet`. */
  color_temperature: number;
  /** Per-phase targets for the brightness automation; null = leave it. */
  cct_on_wake: number | null;
  cct_on_prepare: number | null;
  cct_on_sleep: number | null;
  beyond: BeyondSafetyConfig;
}
/** Low battery: turn controllers / trackers off while asleep. Global (not in night profiles). */
export interface DevicePowerConfig {
  enabled: boolean;
  controllers: boolean;
  trackers: boolean;
  battery_percent: number; // low at or below this (off after the delay), 1–50
  critical_percent: number; // off without waiting for the delay, 0–50 (0 = never)
  min_sleep_minutes: number; // a low device stays on this long in the Sleep phase, 0–720
  hold_pose: boolean; // devices that are off keep their last pose for the game
}
export type DevicePowerStatus = "ready" | "not_running" | "unsupported" | "no_monado";
/** A device with a battery, or one Monado can turn off. */
export interface PowerDevice {
  name: string;
  serial: string;
  kind: "controller" | "tracker" | null;
  connected: boolean;
  can_power_off: boolean;
  battery_percent: number | null;
  charging: boolean;
  /** Would be turned off with the saved settings once asleep long enough. */
  low: boolean;
  /** Would be turned off as soon as you are asleep. */
  critical: boolean;
}
export interface DevicePowerOverview {
  status: DevicePowerStatus;
  detail: string | null;
  devices: PowerDevice[];
}
/** How far from its recording a body part's devices may be (tracking guard). */
export interface GuardLimit {
  enabled: boolean; // off = the devices on this body part always track
  distance_cm: number; // 1–200
  angle_deg: number; // 1–180
}
/** How far a body part may be from its recording in one calibrated position. */
export interface GuardRange {
  distance_cm: number; // 1–200
  angle_deg: number; // 1–180
}
/** The limits calibrated for one way of lying (tracking guard). */
export interface GuardPosition {
  name: string;
  /** How you lay when it was calibrated: world-down in the headset's and the hip tracker's own frame. */
  lying: { head: [number, number, number] | null; hip: [number, number, number] | null };
  head: GuardRange;
  hands: GuardRange;
  hips: GuardRange;
  legs: GuardRange;
}
export type GuardGroup = "head" | "hands" | "hips" | "legs";
export type TrackerRole = "auto" | "hips" | "legs";
/** Tracking guard: a recorded pose for a device that slipped while asleep. Global (not in night profiles). */
export interface TrackingGuardConfig {
  enabled: boolean;
  start_delay_secs: number; // sleep mode on → the sound, 0–3600
  settle_secs: number; // the sound → the recording, 0–60
  record_secs: number; // length of the recording, 10–600
  sound: boolean;
  sound_volume: number; // percent, 5–100
  hold_after_secs: number; // out of its limits this long → its recording is played, 1–600
  head: GuardLimit;
  hands: GuardLimit;
  hips: GuardLimit;
  legs: GuardLimit;
  release_speed_cm_s: number; // a device this fast ... 5–500
  release_turn_deg_s: number; // ... or turning this fast ... 10–720
  release_after_ms: number; // ... for this long gives every device back, 100–3000
  tracker_roles: Record<string, TrackerRole>; // by serial; missing = auto
  /** Calibrated positions; a recording goes by the closest one. head/hands/hips/legs above are the general limits. */
  positions: GuardPosition[];
}
export type GuardStage =
  | "off"
  | "waiting"
  | "settling"
  | "recording"
  | "watching"
  | "calibrate_settle"
  | "calibrate_reference"
  | "calibrate_move";
export type GuardDeviceKind = "headset" | "left_hand" | "right_hand" | "hand" | "tracker";
/** Play a device's recording as the guard decides, always, or never (for the rest of this sleep). */
export type GuardDeviceMode = "auto" | "always" | "never";
/** A device while recording (every one seen) or watching (the recording's, then the others). */
export interface GuardDeviceStatus {
  serial: string;
  kind: GuardDeviceKind | null;
  group: GuardGroup | null;
  tracked: boolean;
  recorded: boolean; // has a part in the recording, so it can be played
  tracked_share: number | null; // 0–1: of the recording (so far) it was tracked for
  held: boolean; // its recording is played in its place
  mode: GuardDeviceMode;
  distance_cm: number | null; // from its recording right now, if tracked
  angle_deg: number | null;
}
/** A recording kept on disk. name null = made when sleep mode started and not saved. */
export interface GuardRecordingInfo {
  id: string;
  name: string | null;
  recorded_at: number; // Unix seconds
  devices: number;
}
export type GuardRecordingAction =
  | { action: "save"; id: string | null; name: string }
  | { action: "play"; id: string }
  | { action: "stop" }
  | { action: "rename"; id: string; name: string }
  | { action: "delete"; id: string };
export interface TrackingGuardState {
  status: {
    stage: GuardStage;
    seconds_left: number | null;
    recorded_at: number | null; // Unix seconds
    position: string | null; // the calibrated position the recording goes by (null = the general limits)
    devices: GuardDeviceStatus[];
    replaying: boolean; // a recording the user asked for is played on all its devices
    name: string | null; // of the recording in use, if it is a saved one
  };
  calibration_seq: number; // bumped when a calibration changed the limits / positions in the config
  problem: string | null;
  recordings: GuardRecordingInfo[]; // saved ones first, newest first
}
export type GuardSupport = "ready" | "not_running" | "unsupported" | "no_monado";
/** A device whose pose Monado can override. */
export interface GuardDevice {
  name: string;
  serial: string;
  kind: GuardDeviceKind;
  tracked: boolean;
  group: GuardGroup; // with the saved settings (a tracker on auto: from where it is now)
}
export interface TrackingGuardOverview {
  support: GuardSupport;
  detail: string | null;
  devices: GuardDevice[];
}
/** "finish" stops a calibration and keeps it, "cancel" discards it. */
export type GuardCommand = "record" | "calibrate" | "finish" | "cancel";
export interface Config {
  block_game_input: boolean;
  auto_launch_overlay: boolean;
  close_to_tray: boolean;
  start_minimized: boolean; // only honoured while close_to_tray is on
  check_for_updates: boolean; // opt-in: ask GitHub for a newer release at launch
  sleep: SleepConfig;
  brightness: BrightnessConfig;
  audio: AudioConfig;
  vrchat: VrchatConfig;
  osc: OscConfig;
  commands: CommandsConfig;
  safety_net: SafetyNetConfig;
  performance: PerformanceConfig;
  headset: HeadsetConfig;
  device_power: DevicePowerConfig;
  tracking_guard: TrackingGuardConfig;
  profiles: NightProfile[];
}

export type LoginOutcome =
  | { kind: "logged_in"; username: string }
  | { kind: "needs_2fa"; methods: string[] }
  | { kind: "failed"; message: string };

export interface LoginStatus {
  logged_in: boolean;
  username: string | null;
}

export interface Friend {
  id: string;
  display_name: string;
}

export interface InviteMessage {
  slot: number;
  message: string;
  can_update: boolean;
  cooldown_minutes: number;
}

/** An automatic reply that answers with a message slot. */
export type ReplyTarget = "invite_reply" | "request_reply" | "decline" | "invite_message";

/** What the next reply will do with its slot (see `vrchat_reply_slot.rs`). */
export type ReplyPlan =
  | { kind: "unchecked"; slot: number }
  | { kind: "use_preferred"; slot: number }
  | { kind: "use_matching"; slot: number }
  | { kind: "repair_preferred"; slot: number }
  | { kind: "write_other"; slot: number }
  | { kind: "blocked"; editable_at: number | null } // Unix seconds
  | { kind: "unknown" };

/** One reply's slot as last seen from VRChat. */
export interface ReplyCheck {
  target: ReplyTarget;
  text: string; // normalized
  slot: number;
  messages: InviteMessage[];
  checked_secs_ago: number | null;
  slot_text: string | null;
  matches: boolean | null;
  plan: ReplyPlan;
  error: string | null;
}

/** A reply / accept that went out without its message because its slot's text
 * couldn't be put back. */
export interface ReplyWarning {
  target: ReplyTarget;
  message: string;
  at: number; // Unix seconds
  slot_free_at: number | null; // Unix seconds
}

export interface State {
  sleep_phase: SleepPhase;
  player_count: number;
  vrchat_world: string | null;
  vrchat_status: string | null;
  vrchat_status_description: string | null;
  brightness_backend: string | null;
  osc_target: string | null;
  audio_target: string | null;
  alarm_active: boolean;
  overlay_running: boolean;
  performance: PerformanceState;
  vrchat_reply_warnings: ReplyWarning[];
  quick: QuickState;
  tracking_guard: TrackingGuardState;
}

export type ColorTempStatus = "ready" | "waiting" | "unsupported" | "no_monado";
/** Quick controls: live values + the ranges the engine accepts. */
export interface QuickState {
  brightness: number;
  fan: number; // requested (runs at 100 while fan_forced)
  levels_known: boolean; // false = not set since launch (values are the phase's level)
  color_temperature: number;
  color_temperature_status: ColorTempStatus;
  brightness_available: boolean;
  brightness_min: number;
  brightness_max: number;
  fan_available: boolean;
  fan_min: number;
  fan_forced: boolean;
}
/** A quick-controls change; omitted/null channels are left alone. */
export interface QuickSet {
  brightness?: number | null;
  fan?: number | null;
  color_temperature?: number | null;
}

export interface PerformanceState {
  /** What NemuriXR last set through vrctl (null = not changed by us). */
  applied: PerformanceLevel;
  /** The last vrctl problem, if any. */
  error: string | null;
}

export type ActivityCategory = "sleep" | "vrchat" | "devices" | "tracking_guard";

/** Something an automation did, for the Activity page. */
export interface ActivityEntry {
  seq: number;
  /** Unix seconds. */
  at: number;
  category: ActivityCategory;
  level: "info" | "warning";
  text: string;
}
