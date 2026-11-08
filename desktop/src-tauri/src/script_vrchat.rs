// VRChat API reads behind the scripts' `is_favorite()` and `my_status()`,
// through NemuriXR's existing signed-in client. Scripts get booleans and
// strings back; the session cookie never reaches them.
//
// - Favourites: the favourite-friend list (+ group names) is fetched on first
//   use and cached for ~6 h per account; a failed fetch isn't retried for a
//   minute. Every page goes through the client's rate limiter.
// - Status: `GET /auth/user` at most every ~2 s (and within the limiter);
//   otherwise the status last seen (sign-in, pipeline `user-update`, our own
//   status pushes) is returned.
use std::time::{Duration, Instant};

use serde_json::Value;

use nemurixr_scripting::MyStatus;

use crate::vrchat_api::{SharedApi, API};

const FAVORITES_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const FAILED_RETRY: Duration = Duration::from_secs(60);
const PAGE: usize = 100;
const MAX_PAGES: usize = 10;
const STATUS_TTL: Duration = Duration::from_secs(2);

/// One favourite friend: user id + the favourite groups it's in (`group_0`…).
#[derive(Clone, Debug, PartialEq)]
pub struct FavEntry {
    pub user_id: String,
    pub tags: Vec<String>,
}

#[derive(Default)]
pub struct Favorites {
    owner: Option<String>,
    fetched: Option<Instant>,
    attempted: Option<Instant>,
    entries: Vec<FavEntry>,
    /// (name e.g. "group_0", display name e.g. "Close friends")
    groups: Vec<(String, String)>,
}

impl Favorites {
    /// Is `user_id` in `group`? "friend" (or "") = any favourite-friend
    /// group; otherwise a group name (`group_1`) or its display name.
    pub fn contains(&self, user_id: &str, group: &str) -> bool {
        let Some(e) = self.entries.iter().find(|e| e.user_id == user_id) else { return false };
        if group.is_empty() || group == "friend" {
            return true;
        }
        let tag = self
            .groups
            .iter()
            .find(|(name, display)| name == group || display.eq_ignore_ascii_case(group))
            .map(|(name, _)| name.as_str())
            .unwrap_or(group);
        e.tags.iter().any(|t| t == tag)
    }

    fn stale(&self, owner: &str, now: Instant) -> bool {
        self.owner.as_deref() != Some(owner) || self.fetched.is_none_or(|t| now.duration_since(t) > FAVORITES_TTL)
    }

    /// Refresh from the API if stale (blocking; called from a script thread).
    pub fn ensure_fresh(&mut self, api: &SharedApi) {
        let Some(owner) = api.lock().unwrap().user_id.clone() else {
            *self = Favorites::default();
            return;
        };
        let now = Instant::now();
        if !self.stale(&owner, now) {
            return;
        }
        if self.owner.as_deref() != Some(owner.as_str()) {
            *self = Favorites { owner: Some(owner.clone()), ..Default::default() };
        }
        if self.attempted.is_some_and(|t| now.duration_since(t) < FAILED_RETRY) {
            return;
        }
        self.attempted = Some(now);
        match fetch(api) {
            Some((entries, groups)) => {
                log::info!("scripts: loaded {} favourite friends", entries.len());
                self.entries = entries;
                self.groups = groups;
                self.fetched = Some(Instant::now());
            }
            None => log::warn!("scripts: couldn't load VRChat favourites (signed out / rate-limited / offline)"),
        }
    }
}

fn get_json(api: &SharedApi, bucket: &'static str, cap: usize, url: &str) -> Option<Value> {
    let (client, cookie) = api.lock().unwrap().read_gate(bucket, cap)?;
    let resp = client.get(url).header("Cookie", cookie).timeout(Duration::from_secs(10)).send().ok()?;
    if !resp.status().is_success() {
        log::warn!("scripts: VRChat returned {} for {}", resp.status(), url.split('?').next().unwrap_or(url));
        return None;
    }
    resp.json().ok()
}

type FavFetch = (Vec<FavEntry>, Vec<(String, String)>);

fn fetch(api: &SharedApi) -> Option<FavFetch> {
    let mut entries: Vec<FavEntry> = Vec::new();
    for page in 0..MAX_PAGES {
        let url = format!("{API}/favorites?type=friend&n={PAGE}&offset={}", page * PAGE);
        let arr = get_json(api, "script_favorites", 20, &url)?;
        let items = arr.as_array()?.clone();
        entries.extend(parse_favorites(&items));
        if items.len() < PAGE {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    // Group names are a nicety (display-name matching); don't fail without them.
    let groups = get_json(api, "script_favorites", 20, &format!("{API}/favorite/groups?type=friend&n=50"))
        .and_then(|v| v.as_array().map(|a| parse_groups(a)))
        .unwrap_or_default();
    Some((entries, groups))
}

pub fn parse_favorites(items: &[Value]) -> Vec<FavEntry> {
    items
        .iter()
        .filter(|f| f.get("type").and_then(Value::as_str).is_none_or(|t| t == "friend"))
        .filter_map(|f| {
            let id = f.get("favoriteId").and_then(Value::as_str)?;
            let tags = f
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            Some(FavEntry { user_id: id.to_string(), tags })
        })
        .collect()
}

pub fn parse_groups(items: &[Value]) -> Vec<(String, String)> {
    items
        .iter()
        .filter_map(|g| {
            let name = g.get("name").and_then(Value::as_str)?;
            let display = g.get("displayName").and_then(Value::as_str).unwrap_or(name);
            Some((name.to_string(), display.to_string()))
        })
        .collect()
}

#[derive(Default)]
pub struct StatusCache {
    refreshed: Option<Instant>,
}

impl StatusCache {
    pub fn get(&mut self, api: &SharedApi) -> MyStatus {
        let now = Instant::now();
        if self.refreshed.is_none_or(|t| now.duration_since(t) >= STATUS_TTL) {
            self.refreshed = Some(now);
            if let Some(user) = get_json(api, "script_status", 20, &format!("{API}/auth/user")) {
                if user.get("id").is_some() {
                    api.lock().unwrap().observe_user(&user);
                }
            }
        }
        let a = api.lock().unwrap();
        if a.user_id.is_none() {
            return MyStatus::default();
        }
        let (status, description) = a.observed_status();
        MyStatus { status: status.unwrap_or_default(), description: description.unwrap_or_default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favourites_match_any_group_or_a_named_one() {
        let items: Vec<Value> = serde_json::from_str(
            r#"[
              {"id":"fvrt_1","type":"friend","favoriteId":"usr_a","tags":["group_0"]},
              {"id":"fvrt_2","type":"friend","favoriteId":"usr_b","tags":["group_2"]},
              {"id":"fvrt_3","type":"world","favoriteId":"wrld_x","tags":["worlds1"]}
            ]"#,
        )
        .unwrap();
        let groups: Vec<Value> =
            serde_json::from_str(r#"[{"name":"group_0","displayName":"Besties"},{"name":"group_2","displayName":"Group 3"}]"#).unwrap();
        let f = Favorites { entries: parse_favorites(&items), groups: parse_groups(&groups), ..Default::default() };
        assert_eq!(f.entries.len(), 2, "worlds are not friends");
        assert!(f.contains("usr_a", "friend"));
        assert!(f.contains("usr_b", ""));
        assert!(f.contains("usr_a", "group_0"));
        assert!(!f.contains("usr_a", "group_2"));
        assert!(f.contains("usr_a", "besties"), "display name, any case");
        assert!(f.contains("usr_b", "Group 3"));
        assert!(!f.contains("usr_c", "friend"));
    }

    #[test]
    fn favourites_go_stale_after_six_hours_or_another_account() {
        let now = Instant::now();
        let mut f = Favorites { owner: Some("usr_me".into()), fetched: Some(now), ..Default::default() };
        assert!(!f.stale("usr_me", now));
        assert!(f.stale("usr_other", now));
        f.fetched = now.checked_sub(FAVORITES_TTL + Duration::from_secs(1));
        if f.fetched.is_some() {
            assert!(f.stale("usr_me", now));
        }
    }
}
