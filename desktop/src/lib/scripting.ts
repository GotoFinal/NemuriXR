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
export const scriptsSetEnabled = (file: string, enabled: boolean) => invoke("scripts_set_enabled", { file, enabled });
export const scriptsSetMaster = (enabled: boolean) => invoke("scripts_set_master", { enabled });
export const scriptsSetCommands = (commands: NamedCommand[]) => invoke<NamedCommand[]>("scripts_set_commands", { commands });
export const scriptsSetOscInput = (oscInput: OscInputConfig) => invoke("scripts_set_osc_input", { oscInput });
export const scriptsReload = (file: string | null) => invoke("scripts_reload", { file });
export const scriptsLog = (since: number) => invoke<LogLine[]>("scripts_log", { since });
export const scriptsOpenFolder = () => invoke("scripts_open_folder");
export const scriptsRead = (file: string) => invoke<string>("scripts_read", { file });
export const scriptsWrite = (file: string, text: string) => invoke("scripts_write", { file, text });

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
