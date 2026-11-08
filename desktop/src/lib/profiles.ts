// Night profiles: helpers shared by the Profiles page and the hints on the
// sections a profile bundles (Auto-Accept, Status Automations, Join
// Notifications). The matching rule mirrors `NightProfile::matches` in core.
import type {
  AutoAcceptConfig,
  Config,
  JoinNotifyConfig,
  NightProfile,
  NightSettings,
  PerformanceLevel,
  PhaseStatus,
  ProfileIcon,
  SleepAutoReplyConfig,
  StatusConfig,
} from "./types";

/** Structural equality for the plain JSON objects config is made of. */
export function deepEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const ka = Object.keys(a as object);
  const kb = Object.keys(b as object);
  if (ka.length !== kb.length) return false;
  return ka.every((k) => deepEqual((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k]));
}

const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v));

/** The live settings, as they are. */
function nightOf(cfg: Config): NightSettings {
  return clone({
    sleep: cfg.sleep,
    brightness: cfg.brightness,
    audio: cfg.audio,
    vrchat: cfg.vrchat,
    osc: cfg.osc,
    commands: cfg.commands,
    safety_net: cfg.safety_net,
    performance: cfg.performance,
    includes_sleep_social: true,
  });
}

/** The fields a profile doesn't own — taken from the live config so they neither
 * count for matching nor get clobbered on apply: calibrated sleep poses +
 * tolerance, the VRChat log dir, the OSC connection, the vrctl path (and all of
 * Performance, or Sleep Status + Sleep Auto-Reply, for profiles saved before
 * those existed; and a missing reply text for the same slot). Mirrors
 * `NightSettings::adopt_globals` in core — keep the two lists the same. */
function adoptGlobals(s: NightSettings, cfg: Config) {
  s.sleep.detection_poses = clone(cfg.sleep.detection_poses);
  s.sleep.detection_pose_tolerance = cfg.sleep.detection_pose_tolerance;
  s.vrchat.log_dir = cfg.vrchat.log_dir;
  s.osc.host = cfg.osc.host;
  s.osc.port = cfg.osc.port;
  s.osc.use_oscquery = cfg.osc.use_oscquery;
  s.performance = s.performance ? s.performance : clone(cfg.performance);
  s.performance.vrctl_path = cfg.performance.vrctl_path;
  if (!s.includes_sleep_social) {
    s.vrchat.sleep_status = clone(cfg.vrchat.sleep_status);
    s.vrchat.sleep_auto_reply = clone(cfg.vrchat.sleep_auto_reply);
    s.includes_sleep_social = true;
  }
  // Profiles saved before the reply texts existed have none: for the slot they
  // share with the live settings, the live text is the one that slot is meant
  // to say (another slot keeps "no text": sent as it is).
  const ar = s.vrchat.sleep_auto_reply;
  const liveAr = cfg.vrchat.sleep_auto_reply;
  if (!ar.invite_reply_text && ar.invite_reply_slot === liveAr.invite_reply_slot) ar.invite_reply_text = liveAr.invite_reply_text;
  if (!ar.request_reply_text && ar.request_reply_slot === liveAr.request_reply_slot)
    ar.request_reply_text = liveAr.request_reply_text;
  const aa = s.vrchat.auto_accept;
  if (!aa.decline_message_text && aa.decline_message_slot === cfg.vrchat.auto_accept.decline_message_slot)
    aa.decline_message_text = cfg.vrchat.auto_accept.decline_message_text;
  if (!aa.invite_message_text && aa.invite_message_slot === cfg.vrchat.auto_accept.invite_message_slot)
    aa.invite_message_text = cfg.vrchat.auto_accept.invite_message_text;
}

export function profileMatches(p: NightProfile, cfg: Config): boolean {
  const mine = clone(p.settings);
  adoptGlobals(mine, cfg);
  return deepEqual(mine, nightOf(cfg));
}

/** Index of the profile the live settings currently equal (the first, if several). */
export function activeProfile(cfg: Config): number {
  return cfg.profiles.findIndex((p) => profileMatches(p, cfg));
}

/** The live settings as a new profile. */
export function profileFromConfig(cfg: Config, name: string, icon: ProfileIcon): NightProfile {
  const settings = nightOf(cfg);
  // Calibration data isn't the profile's: don't carry a copy around.
  settings.sleep.detection_poses = [];
  return { name, icon, settings };
}

/** Copy profile `i`'s settings into the live config (globals kept). */
export function applyProfile(cfg: Config, i: number) {
  const p = cfg.profiles[i];
  if (!p) return;
  const s = clone(p.settings);
  adoptGlobals(s, cfg);
  cfg.sleep = s.sleep;
  cfg.brightness = s.brightness;
  cfg.audio = s.audio;
  cfg.vrchat = s.vrchat;
  cfg.osc = s.osc;
  cfg.commands = s.commands;
  cfg.safety_net = s.safety_net;
  if (s.performance) cfg.performance = s.performance;
}

export const PROFILE_ICONS: { id: ProfileIcon; label: string }[] = [
  { id: "house", label: "Open house" },
  { id: "users", label: "Friends" },
  { id: "star", label: "Favourites" },
  { id: "heart", label: "Partner" },
  { id: "lock", label: "Private" },
  { id: "moon", label: "Quiet night" },
];

/** SVG path data (24×24 viewBox, currentColor fill) for each profile icon. */
export const ICON_PATHS: Record<ProfileIcon, string> = {
  house: "M12 3 2 12h3v8h5v-6h4v6h5v-8h3L12 3Z",
  users: "M16 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6Zm-8 0a3 3 0 1 0 0-6 3 3 0 0 0 0 6Zm0 2c-2.3 0-7 1.2-7 3.5V19h14v-2.5C15 14.2 10.3 13 8 13Zm8 0c-.3 0-.6 0-1 .1 1.2.8 2 2 2 3.4V19h6v-2.5c0-2.3-4.7-3.5-7-3.5Z",
  star: "m12 2 3.1 6.3 6.9 1-5 4.9 1.2 6.8L12 17.8 5.8 21l1.2-6.8-5-4.9 6.9-1L12 2Z",
  heart: "M12 21s-7.5-4.6-9.5-9C1.2 9.2 2.6 5.5 6 5c2-.3 3.9.7 5 2.3 1.1-1.6 3-2.6 5-2.3 3.4.5 4.8 4.2 3.5 7-2 4.4-7.5 9-7.5 9Z",
  lock: "M17 9V7A5 5 0 0 0 7 7v2H5v12h14V9h-2Zm-8-2a3 3 0 0 1 6 0v2H9V7Zm3 10a2 2 0 1 1 0-4 2 2 0 0 1 0 4Z",
  moon: "M12.7 2a8 8 0 1 0 9.3 9.3 7 7 0 0 1-9.3-9.3Z",
};

export const STATUS_LABEL = { join_me: "Join Me", active: "Active", ask_me: "Ask Me", busy: "Busy" } as const;

/** Short human lines describing what a profile does — only what's switched on. */
export function describeProfile(p: NightProfile, nameOf: (id: string) => string): string[] {
  const s = p.settings;
  const out: string[] = [];

  // Who gets in, and how your status follows the room.
  const aa: AutoAcceptConfig = s.vrchat.auto_accept;
  if (aa.enabled) {
    const n = aa.player_ids.length;
    const who =
      aa.list_mode === "whitelist"
        ? n === 0
          ? "no one (empty whitelist)"
          : n <= 3
            ? aa.player_ids.map(nameOf).join(", ")
            : `${n} listed friends`
        : n === 0
          ? "everyone"
          : `everyone except ${n}`;
    const cap = aa.max_players_enabled ? ` · under ${aa.max_players} players` : "";
    out.push(`Auto-accept ${who}${cap}`);
  } else {
    out.push("Auto-accept off");
  }
  const sa: StatusConfig = s.vrchat.status_automations;
  if (sa.enabled) out.push(`Status ${STATUS_LABEL[sa.below_status]} → ${STATUS_LABEL[sa.at_or_above_status]} at ${sa.player_limit} players`);
  // Old profiles (saved before these existed) don't carry them: say nothing.
  const ss = s.includes_sleep_social === false ? undefined : s.vrchat.sleep_status;
  if (ss?.enabled) {
    const asleep = describePhaseStatus(ss.on_sleep);
    const parts = [asleep ? `asleep ${asleep}` : "", ss.restore_on_wake ? "restored on wake" : ""].filter(Boolean);
    if (parts.length) out.push(`Sleep status: ${parts.join(" · ")}`);
  }
  const ar: SleepAutoReplyConfig | undefined = s.includes_sleep_social === false ? undefined : s.vrchat.sleep_auto_reply;
  if (ar?.enabled && (ar.reply_to_invites || ar.reply_to_requests)) {
    const what = [ar.reply_to_invites ? "invites" : "", ar.reply_to_requests ? "requests" : ""].filter(Boolean).join(" & ");
    const who = ar.audience === "everyone" ? "" : ar.audience === "whitelist" ? ` · ${ar.player_ids.length} listed` : ` · except ${ar.player_ids.length}`;
    out.push(`Auto-reply to ${what} while asleep${who}`);
  }
  const jn: JoinNotifyConfig = s.vrchat.join_notifications;
  if (jn.enabled) out.push(`Join sounds${jn.friends_only ? " for friends" : ""}${jn.only_when_alone ? " when alone" : ""}`);

  // The headset and the room while asleep.
  const asleep: string[] = [];
  if (s.brightness.enabled) asleep.push(`screen ${s.brightness.on_sleep.brightness}%`, `fans ${s.brightness.on_sleep.fan}%`);
  const au = s.audio.on_sleep;
  if (s.audio.enabled && au.set_volume) asleep.push(`volume ${au.volume}%`);
  if (s.audio.enabled && au.set_mic) asleep.push(au.mic_muted ? "mic muted" : "mic on");
  const pf = s.performance;
  if (pf?.enabled) asleep.push(...describePerformance(pf.on_sleep));
  if (asleep.length) out.push(`Asleep: ${asleep.join(", ")}`);

  // Getting there and back.
  const sl = s.sleep;
  const times: string[] = [];
  if (sl.schedule_enabled && sl.sleep_at) times.push(`sleep ${sl.sleep_at}`);
  if (sl.wake.enabled && sl.wake_at) times.push(`wake ${sl.wake_at}${sl.wake.alarm_enabled ? " with alarm" : ""}`);
  if (sl.detection_enabled) times.push(`detect after ${sl.detection_minutes} min still`);
  if (times.length) out.push(`Schedule: ${times.join(" · ")}`);

  // The avatar.
  const av: string[] = [];
  if (s.vrchat.sleeping_pose.enabled) {
    const preset = POSE_PRESET[s.vrchat.sleeping_pose.preset] ?? s.vrchat.sleeping_pose.preset;
    av.push(preset ? `sleeping pose (${preset})` : "sleeping pose");
  }
  if (s.safety_net.enabled) av.push("safety net");
  if (av.length) out.push(`Avatar: ${av.join(" · ")}`);

  const extras: string[] = [];
  if (s.osc.on_sleep.length || s.osc.on_prepare.length || s.osc.on_wake.length) extras.push("OSC messages");
  if (s.commands.enabled) extras.push("commands");
  if (extras.length) out.push(`Also: ${extras.join(" · ")}`);
  return out;
}

/** "Busy · “Sleeping zzz”" for a phase's status target ("" = leaves it unchanged). */
export function describePhaseStatus(p: PhaseStatus): string {
  const parts: string[] = [];
  if (p.status) parts.push(STATUS_LABEL[p.status]);
  if (p.description != null) parts.push(p.description === "" ? "no description" : `“${p.description}”`);
  return parts.join(" · ");
}

/** Short labels for a phase's performance targets (only what it changes). */
export function describePerformance(l: PerformanceLevel): string[] {
  const out: string[] = [];
  if (l.render_scale_percent != null) out.push(`${l.render_scale_percent}% resolution`);
  if (l.fps_divisor != null) out.push(FPS_LABEL[l.fps_divisor] ?? `fps ÷${l.fps_divisor}`);
  if (l.refresh_hz != null) out.push(`${l.refresh_hz} Hz`);
  return out;
}
const FPS_LABEL: Record<number, string> = { 1: "full frame rate", 2: "half frame rate", 3: "third frame rate" };

const POSE_PRESET: Record<string, string> = { gogo_loco: "GoGo Loco", gorone: "ごろ寝 EX", custom: "custom OSC" };
