//! Sandboxed event scripts for NemuriXR.
//!
//! Scripts are [Luau](https://luau.org) (Lua 5.1 with a few extras) files in
//! `~/.config/nemurixr/scripts/`. Each enabled script runs on its own thread
//! with its own sandboxed Lua state; it registers handlers
//! (`on("player_joined", function(p) … end)`, timers, `debounce`) and reacts to
//! [`Event`]s through a small host API ([`ScriptHost`]) — no files, network,
//! processes, `require` or `load`. See `docs/SCRIPTING.md`.
//!
//! - [`manager`] — watches the scripts folder, starts/stops/reloads scripts,
//!   fans events out, keeps the log.
//! - `runtime` — one script: the sandboxed Lua state, handler dispatch,
//!   timers, debounce/cancellation, limits.
//! - [`param_script`] — the `name=value` / `#name` / `@sleep` parameter lists.
//! - [`settings`] — per-script settings (`settings { … }`): schema, validation,
//!   the values a script gets and the Scripts tab's view.
//! - [`catalog`] — every avatar parameter seen (persisted), and the fuzzy
//!   search behind parameter fields' suggestions.
//! - [`params`], [`oscquery`], [`chatbox`] — helpers the desktop host uses for
//!   OSC input, OSCQuery and the chatbox.

pub mod catalog;
pub mod chatbox;
pub mod events;
pub mod host;
pub mod log_buffer;
pub mod manager;
pub mod oscquery;
pub mod param_script;
pub mod params;
mod runtime;
pub mod settings;
pub mod value;

pub use events::{Event, EventKind, Stamped};
pub use host::{Me, MyStatus, Player, ScriptHost};
pub use log_buffer::{LogBuffer, LogLine};
pub use manager::{ScriptInfo, ScriptManager, ScriptStatus};
pub use runtime::{Control, Limits, Outcome, ScriptAlert, ScriptRunner};
pub use value::{OscValue, ParamType};

/// Why a handler stopped early (never a script bug).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    /// A newer `debounce` run with the same key (or `cancel(key)`) replaced it.
    Cancelled,
    /// The script is being stopped / reloaded.
    Stopped,
    /// It ran longer than the per-handler time limit.
    Timeout,
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Largest script file that will be loaded.
pub const MAX_SCRIPT_BYTES: u64 = 256 * 1024;

/// Script file extensions that run.
pub const SCRIPT_EXTENSIONS: [&str; 2] = [".lua", ".luau"];

/// A script file name we accept: `[A-Za-z0-9_.-]+` ending in `.lua` or
/// `.luau`, no leading dot, at most 64 characters — so a name can never be a
/// path.
pub fn valid_script_name(name: &str) -> bool {
    SCRIPT_EXTENSIONS.iter().any(|ext| name_with_ext(name, ext))
}

fn name_with_ext(name: &str, ext: &str) -> bool {
    name.len() <= 64
        && name.len() > ext.len()
        && name.ends_with(ext)
        && !name.starts_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_names_cannot_be_paths() {
        assert!(valid_script_name("my-script.lua"));
        assert!(valid_script_name("a_b.c.lua"));
        assert!(valid_script_name("typed.luau"));
        for bad in ["../x.lua", "a/b.lua", ".lua", ".luau", ".hidden.lua", "x.txt", "x .lua", "", "ü.lua", "x.lua.bak"] {
            assert!(!valid_script_name(bad), "{bad}");
        }
        assert!(!valid_script_name(&format!("{}.lua", "a".repeat(61))));
        assert!(valid_script_name(&format!("{}.lua", "a".repeat(60))));
    }
}
