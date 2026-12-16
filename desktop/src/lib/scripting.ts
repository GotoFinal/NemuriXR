// Scripts tab: types + Tauri commands (mirrors desktop/src-tauri/src/script_host.rs).
// Kept apart from api.ts / types.ts so the scripting feature stays self-contained.
import { invoke } from "@tauri-apps/api/core";

export type ScriptStatus = "running" | "stopped" | "error";

export interface ScriptInfo {
  file: string;
  enabled: boolean;
  status: ScriptStatus;
  last_error: string | null;
  started_at_ms: number | null;
  alerts: ScriptAlert[];
}

/** Raised by a script with `alert(key, text)`; an empty key = the script itself failed. */
export interface ScriptAlert {
  file: string;
  key: string;
  text: string;
  since_ms: number;
}

export interface NamedCommand {
  name: string;
  command: string;
}

export interface OscInputConfig {
  advertise: boolean;
  port: number; // 0 = pick a free one
}

export interface OscInputStatus {
  running: boolean;
  udp_port: number | null;
  http_port: number | null;
  advertised: boolean;
  vrchat_oscquery: string | null;
  avatar_id: string | null;
  params_known: number;
  packets: number;
}

export interface ScriptsOverview {
  dir: string;
  enabled: boolean;
  scripts: ScriptInfo[];
  commands: NamedCommand[];
  osc_input: OscInputConfig;
  osc_status: OscInputStatus;
  signed_in: boolean;
}

export interface LogLine {
  seq: number;
  at_ms: number;
  script: string;
  level: "debug" | "info" | "warn" | "error";
  text: string;
}

export const scriptsOverview = () => invoke<ScriptsOverview>("scripts_overview");
export const scriptsAlerts = () => invoke<ScriptAlert[]>("scripts_alerts");
export const scriptsSetEnabled = (file: string, enabled: boolean) => invoke("scripts_set_enabled", { file, enabled });
export const scriptsSetMaster = (enabled: boolean) => invoke("scripts_set_master", { enabled });
export const scriptsSetCommands = (commands: NamedCommand[]) => invoke<NamedCommand[]>("scripts_set_commands", { commands });
export const scriptsSetOscInput = (oscInput: OscInputConfig) => invoke("scripts_set_osc_input", { oscInput });
export const scriptsReload = (file: string | null) => invoke("scripts_reload", { file });
export const scriptsLog = (since: number) => invoke<LogLine[]>("scripts_log", { since });
export const scriptsOpenFolder = () => invoke("scripts_open_folder");
export const scriptsRead = (file: string) => invoke<string>("scripts_read", { file });
export const scriptsWrite = (file: string, text: string) => invoke("scripts_write", { file, text });

// ---- per-script settings (crates/scripting/src/settings.rs) ----

export type SettingType = "bool" | "number" | "string" | "choice" | "param" | "list" | "lines" | "button";
export type SettingValue = boolean | number | string | string[];

/** One setting a script declared with `settings { … }`. */
export interface SettingDef {
  key: string;
  label: string;
  help: string | null;
  group: string | null;
  type: SettingType;
  /** null for a button. */
  default: SettingValue;
  /** Changes reach the running script in place (no reload); always true for a button. */
  live: boolean;
  // number
  min?: number | null;
  max?: number | null;
  step?: number | null;
  integer?: boolean;
  // string
  max_length?: number;
  // choice
  options?: string[];
}

/** A `lines` entry param_script would skip (index into the list). */
export interface LineHint {
  index: number;
  error: string;
}

export interface SettingsView {
  file: string;
  /** null: no settings declared, or the script failed before declaring (see error). */
  schema: SettingDef[] | null;
  error: string | null;
  /** As stored in the config (including keys the script doesn't declare). */
  stored: Record<string, unknown>;
  /** What the script gets. */
  values: Record<string, SettingValue>;
  /** key → why its stored value isn't used (the default is). */
  warnings: Record<string, string>;
  line_hints: Record<string, LineHint[]>;
  unknown: string[];
}

export interface SettingsCheck {
  /** key → problem ("" = the settings as a whole). */
  errors: Record<string, string>;
  line_hints: Record<string, LineHint[]>;
}

/** Edits: key → new value, null = back to the default. */
export type SettingsUpdate = Record<string, SettingValue | null>;

export const scriptsSettings = (file: string) => invoke<SettingsView>("scripts_settings", { file });
export const scriptsCheckSettings = (file: string, values: SettingsUpdate) =>
  invoke<SettingsCheck>("scripts_check_settings", { file, values });
export const scriptsSetSettings = (file: string, values: SettingsUpdate) =>
  invoke<SettingsView>("scripts_set_settings", { file, values });
/** Press a `button` setting of a running script. */
export const scriptsPress = (file: string, key: string) => invoke("scripts_press", { file, key });

// ---- avatar parameter suggestions (crates/scripting/src/catalog.rs) ----

export type ParamType = "bool" | "int" | "float";

export interface ParamSuggestion {
  name: string;
  type: ParamType;
  last_seen_ms: number;
  /** On the avatar you're wearing now. */
  on_avatar: boolean;
  /** Matched [start, end) character ranges in `name`. */
  hits: [number, number][];
}

export interface ParamSuggestions {
  items: ParamSuggestion[];
  known: number;
  /** A lookup of the current avatar's parameters started; ask again shortly. */
  refreshing: boolean;
}

export interface OscInputOverview {
  osc_input: OscInputConfig;
  osc_status: OscInputStatus;
  known_params: number;
}
export const oscInputOverview = () => invoke<OscInputOverview>("osc_input_overview");

export const paramsSuggest = (query: string, limit = 12) => invoke<ParamSuggestions>("params_suggest", { query, limit });

/** Same rule as the backend: letters, digits, - _ . ending in .lua or .luau, no leading dot. */
export function validScriptName(name: string): boolean {
  return /^[A-Za-z0-9_\-][A-Za-z0-9_.\-]*\.luau?$/.test(name) && name.length <= 64;
}

export const NEW_SCRIPT_TEMPLATE = `-- New NemuriXR script (Lua). See docs/SCRIPTING.md for the API.

on("player_joined", function(p)
    if not p.is_local then
        log(p.name .. " joined")
    end
end)
`;
