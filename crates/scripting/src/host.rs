// What a script can reach outside its sandbox. The desktop app implements
// this over its engine (sleep phase, VRChat log roster, OSC, the signed-in
// VRChat API client); tests use a mock. Nothing here hands out credentials,
// paths or arbitrary command lines.
use mlua::{Lua, Table};
use serde::Serialize;

use crate::value::{OscValue, ParamType};

/// The local VRChat user (from the log, else the signed-in account).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Me {
    /// `usr_…`, or "" if not known yet.
    pub id: String,
    pub name: String,
    /// NemuriXR is signed in to the VRChat API (favourites, status work).
    pub signed_in: bool,
}

/// Someone in the current instance.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Player {
    pub name: String,
    /// `usr_…` when the log line carried it.
    pub user_id: Option<String>,
    pub is_local: bool,
}

/// The signed-in account's status (`""` when unknown / signed out).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MyStatus {
    /// API value: "join me", "active", "ask me", "busy" or "offline".
    pub status: String,
    pub description: String,
}

pub trait ScriptHost: Send + Sync + 'static {
    /// Wall-clock ms (scripts' `now()`); overridable so tests can fake time.
    fn now_ms(&self) -> i64 {
        crate::wall_ms()
    }
    /// "awake" | "prepare" | "sleep".
    fn sleep_phase(&self) -> String;
    fn me(&self) -> Me;
    /// Everyone currently in the instance (including you).
    fn players(&self) -> Vec<Player>;
    /// Type + current value of an avatar parameter, `None` if the current
    /// avatar doesn't have it (or nothing is known).
    fn param(&self, name: &str) -> Option<(ParamType, OscValue)>;
    /// Send `/avatar/parameters/<name>` to VRChat.
    fn send_param(&self, name: &str, value: OscValue);
    /// VRChat chatbox (`/chatbox/input`), rate-limited by the host. False if
    /// the text was dropped.
    fn chatbox(&self, text: &str) -> bool;
    /// Is `user_id` in your VRChat favourites `group` ("friend" = any friend
    /// group)? False when signed out.
    fn is_favorite(&self, user_id: &str, group: &str) -> bool;
    fn my_status(&self) -> MyStatus;
    /// Start the user-defined command `name`; Err says why not.
    fn run_command(&self, name: &str) -> Result<(), String>;
    /// Is the script file enabled in the config?
    fn script_enabled(&self, file: &str) -> bool;
    /// Turn a script off in the config (after it errored repeatedly).
    fn disable_script(&self, file: &str);
    /// The script's stored settings (`scripting.settings[file]`), as saved —
    /// validated against what the script declares when it calls `settings`.
    fn script_settings(&self, _file: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
        None
    }
}

impl Me {
    /// `{ id, name, signed_in }` for scripts.
    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("id", self.id.as_str())?;
        t.set("name", self.name.as_str())?;
        t.set("signed_in", self.signed_in)?;
        Ok(t)
    }
}

impl Player {
    /// `{ name, user_id, is_local }` for scripts (`user_id` is nil when unknown).
    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("name", self.name.as_str())?;
        t.set("user_id", self.user_id.as_deref())?;
        t.set("is_local", self.is_local)?;
        Ok(t)
    }
}

impl MyStatus {
    /// `{ status, description }` for scripts.
    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("status", self.status.as_str())?;
        t.set("description", self.description.as_str())?;
        Ok(t)
    }
}
