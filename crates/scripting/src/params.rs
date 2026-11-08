// What NemuriXR knows about the current avatar's parameters: their types and
// latest values, from VRChat's OSCQuery tree (fetched on avatar change) and
// kept current by the OSC VRChat sends us and by what scripts send.
use std::collections::HashMap;
use std::sync::RwLock;

use crate::value::{OscValue, ParamType};

/// Most parameters tracked (VRChat avatars have a few hundred at most).
const MAX_PARAMS: usize = 4096;

#[derive(Default)]
pub struct ParamStore {
    inner: RwLock<Inner>,
}

#[derive(Default)]
struct Inner {
    avatar_id: Option<String>,
    params: HashMap<String, (ParamType, OscValue)>,
}

impl ParamStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn avatar_id(&self) -> Option<String> {
        self.inner.read().unwrap().avatar_id.clone()
    }

    pub fn get(&self, name: &str) -> Option<(ParamType, OscValue)> {
        self.inner.read().unwrap().params.get(name).copied()
    }

    pub fn len(&self) -> usize {
        self.inner.read().unwrap().params.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A new avatar: forget the old one's parameters. Returns true when the id
    /// actually changed.
    pub fn avatar_changed(&self, avatar_id: &str) -> bool {
        let mut g = self.inner.write().unwrap();
        let changed = g.avatar_id.as_deref() != Some(avatar_id);
        g.avatar_id = Some(avatar_id.to_string());
        g.params.clear();
        changed
    }

    /// Replace everything with an OSCQuery snapshot. Values seen on OSC since
    /// are as fresh, so the snapshot only fills in what we don't know when
    /// `keep_live` is set.
    pub fn apply_snapshot(&self, avatar_id: Option<String>, params: Vec<(String, ParamType, OscValue)>, keep_live: bool) {
        let mut g = self.inner.write().unwrap();
        if avatar_id.is_some() && avatar_id != g.avatar_id {
            g.params.clear();
            g.avatar_id = avatar_id;
        } else if !keep_live {
            g.params.clear();
        }
        for (name, ty, v) in params.into_iter().take(MAX_PARAMS) {
            if keep_live && g.params.contains_key(&name) {
                continue;
            }
            g.params.insert(name, (ty, v.convert(ty)));
        }
    }

    /// A value VRChat sent (or we sent). Keeps a known type; a new name takes
    /// the OSC value's type.
    pub fn observe(&self, name: &str, value: OscValue) {
        let mut g = self.inner.write().unwrap();
        if let Some(entry) = g.params.get_mut(name) {
            entry.1 = value.convert(entry.0);
        } else if g.params.len() < MAX_PARAMS {
            g.params.insert(name.to_string(), (value.param_type(), value));
        }
    }

    /// One parameter's live state from OSCQuery (`None` = the avatar lacks it).
    pub fn set_one(&self, name: &str, found: Option<(ParamType, OscValue)>) {
        let mut g = self.inner.write().unwrap();
        match found {
            Some((ty, v)) => {
                if g.params.len() < MAX_PARAMS || g.params.contains_key(name) {
                    g.params.insert(name.to_string(), (ty, v.convert(ty)));
                }
            }
            None => {
                g.params.remove(name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_types_and_resets_on_avatar_change() {
        let s = ParamStore::new();
        s.apply_snapshot(Some("avtr_a".into()), vec![("Flag".into(), ParamType::Bool, OscValue::Bool(false))], false);
        s.observe("Flag", OscValue::Int(1)); // odd sender: still a bool
        assert_eq!(s.get("Flag"), Some((ParamType::Bool, OscValue::Bool(true))));
        s.observe("VelocityX", OscValue::Float(0.5));
        assert_eq!(s.get("VelocityX").unwrap().0, ParamType::Float);
        assert!(s.avatar_changed("avtr_b"));
        assert!(s.get("Flag").is_none());
        assert!(!s.avatar_changed("avtr_b"));
    }

    #[test]
    fn snapshot_can_keep_live_values() {
        let s = ParamStore::new();
        s.avatar_changed("avtr_a");
        s.observe("A", OscValue::Int(7));
        s.apply_snapshot(
            Some("avtr_a".into()),
            vec![("A".into(), ParamType::Int, OscValue::Int(1)), ("B".into(), ParamType::Float, OscValue::Float(0.0))],
            true,
        );
        assert_eq!(s.get("A"), Some((ParamType::Int, OscValue::Int(7))), "live value wins");
        assert!(s.get("B").is_some());
        s.set_one("B", None);
        assert!(s.get("B").is_none());
    }
}
