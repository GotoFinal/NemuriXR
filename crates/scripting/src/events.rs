// Events scripts can register for with `on(name, function(e) … end)`.
use mlua::{Lua, Table};

use crate::host::Player;
use crate::value::OscValue;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// NemuriXR's sleep phase changed: `old`/`new` are "awake" | "prepare" |
    /// "sleep", `trigger` is "manual" | "schedule" | "detection". Scripts see
    /// `e.old`, `e.new` (also `e.phase`) and `e.trigger`.
    SleepPhase { old: String, new: String, trigger: String },
    /// Joined an instance (`left` = false) or left one (`left` = true, empty ids).
    WorldChanged { world_id: String, instance: String, world_name: String, left: bool },
    PlayerJoined(Player),
    PlayerLeft(Player),
    /// VRChat's `/avatar/change` (the new avatar id).
    AvatarChanged { avatar_id: String },
    /// An avatar parameter VRChat sent (`name` without `/avatar/parameters/`).
    Osc { name: String, value: OscValue },
}

/// An event plus when NemuriXR saw it (wall-clock ms). Events older than a
/// script's start are not delivered to it.
#[derive(Clone, Debug)]
pub struct Stamped {
    pub at_ms: i64,
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    SleepPhase,
    WorldChanged,
    PlayerJoined,
    PlayerLeft,
    AvatarChanged,
    Osc,
}

impl EventKind {
    pub const ALL: [EventKind; 6] = [
        EventKind::SleepPhase,
        EventKind::WorldChanged,
        EventKind::PlayerJoined,
        EventKind::PlayerLeft,
        EventKind::AvatarChanged,
        EventKind::Osc,
    ];

    pub fn name(self) -> &'static str {
        match self {
            EventKind::SleepPhase => "sleep_phase",
            EventKind::WorldChanged => "world_changed",
            EventKind::PlayerJoined => "player_joined",
            EventKind::PlayerLeft => "player_left",
            EventKind::AvatarChanged => "avatar_changed",
            EventKind::Osc => "osc",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub(crate) fn bit(self) -> u32 {
        1 << self.index()
    }
}

impl Event {
    pub fn kind(&self) -> EventKind {
        match self {
            Event::SleepPhase { .. } => EventKind::SleepPhase,
            Event::WorldChanged { .. } => EventKind::WorldChanged,
            Event::PlayerJoined(_) => EventKind::PlayerJoined,
            Event::PlayerLeft(_) => EventKind::PlayerLeft,
            Event::AvatarChanged { .. } => EventKind::AvatarChanged,
            Event::Osc { .. } => EventKind::Osc,
        }
    }

    /// The table a handler receives.
    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Table> {
        let t = lua.create_table()?;
        match self {
            Event::SleepPhase { old, new, trigger } => {
                t.set("old", old.as_str())?;
                t.set("new", new.as_str())?;
                t.set("phase", new.as_str())?;
                t.set("trigger", trigger.as_str())?;
            }
            Event::WorldChanged { world_id, instance, world_name, left } => {
                t.set("world_id", world_id.as_str())?;
                t.set("instance", instance.as_str())?;
                t.set("world_name", world_name.as_str())?;
                t.set("left", *left)?;
            }
            Event::PlayerJoined(p) | Event::PlayerLeft(p) => return p.to_lua(lua),
            Event::AvatarChanged { avatar_id } => {
                t.set("avatar_id", avatar_id.as_str())?;
            }
            Event::Osc { name, value } => {
                t.set("name", name.as_str())?;
                t.set("value", value.to_lua())?;
            }
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for k in EventKind::ALL {
            assert_eq!(EventKind::from_name(k.name()), Some(k));
        }
        assert_eq!(EventKind::from_name("player_join"), None);
    }

    #[test]
    fn player_tables_have_nil_for_a_missing_id() {
        let lua = Lua::new();
        let p = Player { name: "Bob".into(), user_id: None, is_local: false };
        let t = Event::PlayerJoined(p).to_lua(&lua).unwrap();
        assert_eq!(t.get::<String>("name").unwrap(), "Bob");
        assert!(t.get::<mlua::Value>("user_id").unwrap().is_nil());
        assert!(!t.get::<bool>("is_local").unwrap());
    }

    #[test]
    fn sleep_phase_has_new_and_phase() {
        let lua = Lua::new();
        let e = Event::SleepPhase { old: "awake".into(), new: "sleep".into(), trigger: "manual".into() };
        let t = e.to_lua(&lua).unwrap();
        assert_eq!(t.get::<String>("new").unwrap(), "sleep");
        assert_eq!(t.get::<String>("phase").unwrap(), "sleep");
        assert_eq!(t.get::<String>("old").unwrap(), "awake");
    }
}
