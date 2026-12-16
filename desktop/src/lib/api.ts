import { invoke } from "@tauri-apps/api/core";
import type { ActivityEntry, Config, DevicePowerOverview, Friend, GuardCommand, GuardDeviceMode, GuardRecordingAction, TrackingGuardOverview, InviteMessage, LoginOutcome, LoginStatus, QuickSet, ReplyCheck, ReplyTarget, SleepPhase, State } from "./types";

export const getConfig = () => invoke<Config>("get_config");
export const setConfig = (config: Config) => invoke("set_config", { config });
export const getState = () => invoke<State>("get_state");
export const setPhase = (phase: SleepPhase) => invoke("set_phase", { phase });
export const testSound = (kind: "join" | "leave") => invoke("test_sound", { kind });
export const testAlarm = () => invoke("test_alarm");
export const stopAlarm = () => invoke("stop_alarm");
export const applyBrightness = (which: SleepPhase) => invoke("apply_brightness", { which });
export const sendOsc = (which: SleepPhase) => invoke("send_osc", { which });
export const applyAudio = (which: SleepPhase) => invoke("apply_audio", { which });
export const applyPerformance = (which: SleepPhase) => invoke("apply_performance", { which });
export const testCommand = (which: SleepPhase) => invoke("test_command", { which });
export const testSleepingPose = (which: "back" | "front" | "left" | "right") =>
  invoke("test_sleeping_pose", { which });
export const launchOverlay = () => invoke<boolean>("launch_overlay");
/** Quick controls (brightness / fan / color temperature); rejects out-of-range values. */
export const quickSet = (values: QuickSet) => invoke("quick_set", { values });
/** Controllers / trackers with their batteries, and whether Monado can turn them off. */
export const devicePowerOverview = () => invoke<DevicePowerOverview>("device_power_overview");
/** Turn one device off now (rejects with the reason when it can't be). */
export const devicePowerOff = (serial: string) => invoke("device_power_off", { serial });
/** The devices whose pose Monado can override, and whether it can at all. */
export const trackingGuardOverview = () => invoke<TrackingGuardOverview>("tracking_guard_overview");
/** Record again, calibrate, or stop calibrating (rejects with the reason when it can't be done). */
export const trackingGuardCommand = (command: GuardCommand) => invoke("tracking_guard_command", { command });
/** Play one device's recording always, never, or as the guard decides, for the rest of this sleep. */
export const trackingGuardDeviceMode = (serial: string, mode: GuardDeviceMode) =>
  invoke("tracking_guard_device_mode", { serial, mode });
/** Save, play, stop, rename or delete a recording (rejects with the reason when it can't be done). */
export const trackingGuardRecording = (recording: GuardRecordingAction) =>
  invoke("tracking_guard_recording", { recording });
/** Play the guard's sound at the saved volume. */
export const trackingGuardTestSound = () => invoke("tracking_guard_test_sound");
/** Activity entries after `since` (a `seq`), oldest first. */
export const activityLog = (since: number) => invoke<ActivityEntry[]>("activity_log", { since });
export const activityClear = () => invoke("activity_clear");

// Version + updates
export interface UpdateInfo {
  version: string;
  url: string;
}
export const appVersion = () => invoke<string>("app_version");
export const checkUpdate = () => invoke<UpdateInfo | null>("check_update");

// Bigscreen Beyond udev rule
export type BeyondStatus = "absent" | "needs_rule" | "ready";
export const beyondStatus = () => invoke<BeyondStatus>("beyond_status");
export const beyondRuleText = () => invoke<string>("beyond_rule_text");
export const installBeyondRule = () => invoke("install_beyond_rule");

/** "message" = sent with an invite, "response" = reply to an invite,
 * "requestResponse" = reply to an invite request. */
export type MessageKind = "message" | "response" | "requestResponse";

// VRChat account
export const vrchatStatus = () => invoke<LoginStatus>("vrchat_status");
export const vrchatLogin = (username: string, password: string) => invoke<LoginOutcome>("vrchat_login", { username, password });
export const vrchatVerify2fa = (method: string, code: string) => invoke<LoginOutcome>("vrchat_verify_2fa", { method, code });
export const vrchatLogout = () => invoke<LoginStatus>("vrchat_logout");
export const vrchatFriends = () => invoke<Friend[]>("vrchat_friends");
export const vrchatRefreshFriends = () => invoke<Friend[]>("vrchat_refresh_friends");
/** Cached for 5 min by the backend; `force` reloads (at most every 15 s). */
export const vrchatMessages = (kind: MessageKind, force = false) => invoke<InviteMessage[]>("vrchat_messages", { kind, force });
/** One automatic reply's slot: its text, what the slot says, what the next reply does. */
export const vrchatReplyCheck = (target: ReplyTarget, slot: number, text: string, force = false) =>
  invoke<ReplyCheck>("vrchat_reply_check", { target, slot, text, force });
export const vrchatUpdateMessage = (kind: MessageKind, slot: number, text: string) =>
  invoke<InviteMessage[]>("vrchat_update_message", { kind, slot, text });

/** The longest invite / response message (characters). */
export const INVITE_MESSAGE_MAX = 64;

/** Normalize a reply text like the backend (`normalize_invite_message`), which
 * follows OyasumiVR: trimmed, whitespace runs collapsed to one space, control
 * characters dropped, cut to 64 characters (no trailing space). */
export function normalizeInviteMessage(s: string): string {
  const collapsed = s
    .replace(/[\s\u0085\ufeff]+/g, " ")
    .replace(/\p{Cc}/gu, "")
    .replace(/ {2,}/g, " ")
    .trim();
  return Array.from(collapsed).slice(0, INVITE_MESSAGE_MAX).join("").trimEnd();
}
