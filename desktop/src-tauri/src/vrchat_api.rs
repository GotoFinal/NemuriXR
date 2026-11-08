// VRChat API client + authentication.
//
// Security: we never persist the password (it's used once to obtain a session
// cookie, then dropped). The session cookies (`auth`, `twoFactorAuth`) are kept
// in the OS keyring (Secret Service) — encrypted at rest, unlocked with your
// login session — rather than in a plaintext settings file.
//
// Auth flow mirrors VRChat's API: GET /auth/user with HTTP Basic auth; if it
// returns `requiresTwoFactorAuth`, POST the code to /auth/twofactorauth/<m>/verify.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use reqwest::blocking::{Client, Response};
use reqwest::header::SET_COOKIE;
use serde::Serialize;
use serde_json::Value;

const API: &str = "https://api.vrchat.cloud/api/1";
const KEYRING_SERVICE: &str = "NemuriXR";
const KEY_AUTH: &str = "vrchat_auth";
const KEY_2FA: &str = "vrchat_twofactor";

/// Result of a login / 2FA attempt, serialized to the frontend.
#[derive(Serialize)]
#[serde(tag = "kind")]
pub enum LoginOutcome {
    #[serde(rename = "logged_in")]
    LoggedIn { username: String },
    #[serde(rename = "needs_2fa")]
    Needs2fa { methods: Vec<String> },
    #[serde(rename = "failed")]
    Failed { message: String },
}

/// Login status snapshot for the UI.
#[derive(Serialize, Clone)]
pub struct LoginStatus {
    pub logged_in: bool,
    pub username: Option<String>,
}

/// A VRChat friend, for the auto-accept whitelist picker.
#[derive(Serialize, Clone)]
pub struct Friend {
    pub id: String,
    pub display_name: String,
}

/// One of the user's 12 invite-message templates (slots 0–11).
#[derive(Serialize, Clone)]
pub struct InviteMessage {
    pub slot: u32,
    pub message: String,
    /// False while the slot is in its edit cooldown.
    pub can_update: bool,
    /// Minutes left before this slot can be edited again.
    pub cooldown_minutes: u32,
}

/// Sliding-window rate limiter. VRChat permits API use but dislikes spam, so
/// every write is capped per-minute (plus a global cap). Mirrors OyasumiVR's
/// limits. Our triggers are event-driven (websocket + log), so this is mostly a
/// safety net.
#[derive(Default)]
struct RateLimiter {
    hits: HashMap<&'static str, Vec<Instant>>,
}

impl RateLimiter {
    fn under(&mut self, key: &'static str, now: Instant, cap: usize) -> bool {
        let v = self.hits.entry(key).or_default();
        v.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        v.len() < cap
    }

    /// Allow a call of `key` (per-minute `cap`) counted only against its own
    /// bucket — for paged reads that shouldn't eat the global action budget.
    fn allow_own(&mut self, key: &'static str, cap: usize) -> bool {
        let now = Instant::now();
        if !self.under(key, now, cap) {
            return false;
        }
        self.hits.get_mut(key).unwrap().push(now);
        true
    }

    /// Allow a call of `key` (per-minute `cap`) if both it and the global cap
    /// (15/min) have room; records the call when allowed.
    fn allow(&mut self, key: &'static str, cap: usize) -> bool {
        let now = Instant::now();
        if !self.under("__global", now, 15) || !self.under(key, now, cap) {
            return false;
        }
        self.hits.get_mut("__global").unwrap().push(now);
        self.hits.get_mut(key).unwrap().push(now);
        true
    }
}

pub struct Api {
    client: Client,
    auth_cookie: Option<String>,
    two_factor_cookie: Option<String>,
    pub user_id: Option<String>,
    pub username: Option<String>,
    /// Our account's status + description as last seen (see `observe_user`).
    status: Option<String>,
    status_description: Option<String>,
    limiter: RateLimiter,
}

impl Api {
    pub fn new() -> Self {
        let ua = format!("NemuriXR/{} (https://github.com/eidenz/nemurixr)", env!("CARGO_PKG_VERSION"));
        let client = Client::builder()
            .user_agent(ua)
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| Client::new());
        let mut api =
            Self {
            client,
            auth_cookie: None,
            two_factor_cookie: None,
            user_id: None,
            username: None,
            status: None,
            status_description: None,
            limiter: RateLimiter::default(),
        };
        api.load_cookies();
        api
    }

    /// The websocket auth token (the `auth` session cookie value).
    pub fn auth_token(&self) -> Option<String> {
        self.auth_cookie.clone()
    }

    /// Accept an invite request by inviting the user into our instance.
    /// `message_slot` optionally attaches one of the user's invite messages.
    pub fn invite_user(&mut self, user_id: &str, instance_id: &str, message_slot: Option<u32>) -> bool {
        if self.user_id.is_none() {
            return false;
        }
        if !self.limiter.allow("invite", 12) {
            log::warn!("VRChat: invite rate-limited, skipping");
            return false;
        }
        let mut body = serde_json::json!({ "instanceId": instance_id });
        if let Some(slot) = message_slot {
            body["messageSlot"] = serde_json::json!(slot);
        }
        match self
            .client
            .post(format!("{API}/invite/{user_id}"))
            .header("Cookie", self.cookie_header())
            .json(&body)
            .send()
        {
            Ok(r) => r.status().is_success(),
            Err(e) => {
                log::warn!("VRChat invite failed: {e}");
                false
            }
        }
    }

    /// Answer an invite or invite request without accepting it
    /// (`POST /invite/{notificationId}/response` with `responseSlot`). For an
    /// invite request the slot is one of your `requestResponse` messages; for
    /// an invite, one of your `response` messages (see `message_kind`).
    pub fn respond_invite(&mut self, notification_id: &str, slot: u32) -> bool {
        if !self.limiter.allow("invite", 12) {
            log::warn!("VRChat: invite response rate-limited, skipping");
            return false;
        }
        match self
            .client
            .post(format!("{API}/invite/{notification_id}/response"))
            .header("Cookie", self.cookie_header())
            .json(&serde_json::json!({ "responseSlot": slot }))
            .send()
        {
            Ok(r) => r.status().is_success(),
            Err(e) => {
                log::warn!("VRChat invite response failed: {e}");
                false
            }
        }
    }

    /// Fetch a message-template list. `kind` is "message" (invite messages),
    /// "response" (replies to invites) or "requestResponse" (replies to invite
    /// requests). 12 slots (0–11).
    pub fn messages(&mut self, kind: &str) -> Result<Vec<InviteMessage>, String> {
        let kind = message_kind(kind);
        let Some(uid) = self.user_id.clone() else { return Err("Not signed in".into()) };
        if !self.limiter.allow("messages", 6) {
            return Err("Too many requests; try again shortly".into());
        }
        let resp = self
            .client
            .get(format!("{API}/message/{uid}/{kind}"))
            .header("Cookie", self.cookie_header())
            .send()
            .map_err(net_error)?;
        if !resp.status().is_success() {
            return Err(format!("VRChat returned {}", resp.status()));
        }
        let body: Value = resp.json().map_err(net_error)?;
        Ok(parse_messages(body))
    }

    /// Update a message slot's text. VRChat rate-limits this to roughly once per
    /// hour per slot. Returns the refreshed list on success.
    pub fn update_message(&mut self, kind: &str, slot: u32, text: &str) -> Result<Vec<InviteMessage>, String> {
        let kind = message_kind(kind);
        let Some(uid) = self.user_id.clone() else { return Err("Not signed in".into()) };
        if !self.limiter.allow("messages", 6) {
            return Err("Too many requests; try again shortly".into());
        }
        let resp = self
            .client
            .put(format!("{API}/message/{uid}/{kind}/{slot}"))
            .header("Cookie", self.cookie_header())
            .json(&serde_json::json!({ "message": text }))
            .send()
            .map_err(net_error)?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err("VRChat only allows editing a message once per hour. Try again later.".into());
        }
        if !resp.status().is_success() {
            let body: Value = resp.json().unwrap_or(Value::Null);
            let msg = body
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Couldn't update the message")
                .to_string();
            return Err(msg);
        }
        let body: Value = resp.json().map_err(net_error)?;
        Ok(parse_messages(body))
    }

    /// Hide (dismiss) a notification after handling it.
    pub fn hide_notification(&mut self, notification_id: &str) -> bool {
        if !self.limiter.allow("hide_notification", 3) {
            return false;
        }
        match self
            .client
            .put(format!("{API}/auth/user/notifications/{notification_id}/hide"))
            .header("Cookie", self.cookie_header())
            .send()
        {
            Ok(r) => r.status().is_success(),
            Err(e) => {
                log::warn!("VRChat hide notification failed: {e}");
                false
            }
        }
    }

    /// Set the account status ("join me" / "active" / "ask me" / "busy")
    /// and/or its description in one `PUT /users/{id}`; `None` fields are left
    /// out of the request (unchanged). Rate-limited by the "status" bucket.
    pub fn set_status(&mut self, status: Option<&str>, description: Option<&str>) -> bool {
        let Some(uid) = self.user_id.clone() else { return false };
        if status.is_none() && description.is_none() {
            return true;
        }
        if !self.limiter.allow("status", 6) {
            log::warn!("VRChat: status change rate-limited, skipping");
            return false;
        }
        let mut body = serde_json::json!({});
        if let Some(s) = status {
            body["status"] = serde_json::json!(s);
        }
        if let Some(d) = description {
            body["statusDescription"] = serde_json::json!(d);
        }
        match self.client.put(format!("{API}/users/{uid}")).header("Cookie", self.cookie_header()).json(&body).send() {
            Ok(r) if r.status().is_success() => {
                // The reply is the updated user; fall back to what we sent.
                let user: Value = r.json().unwrap_or(Value::Null);
                self.observe_user(&user);
                if user.get("status").is_none() {
                    if let Some(s) = status {
                        self.status = Some(s.to_string());
                    }
                }
                if user.get("statusDescription").is_none() {
                    if let Some(d) = description {
                        self.status_description = Some(d.to_string());
                    }
                }
                true
            }
            Ok(r) => {
                log::warn!("VRChat set status returned {}", r.status());
                false
            }
            Err(e) => {
                log::warn!("VRChat set status failed: {e}");
                false
            }
        }
    }

    /// Take `status` / `statusDescription` from a user object (from
    /// /auth/user, a status update reply, or a pipeline `user-update`).
    pub fn observe_user(&mut self, user: &Value) {
        if let Some(s) = user.get("status").and_then(Value::as_str) {
            self.status = Some(s.to_string());
        }
        if let Some(d) = user.get("statusDescription").and_then(Value::as_str) {
            self.status_description = Some(d.to_string());
        }
    }

    /// The status / description as last seen (None = not known yet).
    pub fn observed_status(&self) -> (Option<String>, Option<String>) {
        (self.status.clone(), self.status_description.clone())
    }

    /// Start a friends-list fetch (counted once against the global cap).
    /// False if logged out / rate-limited.
    fn begin_friends_fetch(&mut self) -> bool {
        self.auth_cookie.is_some() && self.limiter.allow("friends", 15)
    }

    /// Gate ONE page of a friends fetch. Hands out the client + cookie so the
    /// network call itself runs WITHOUT holding the Api lock (otherwise the 1 s
    /// status poll stalls behind it).
    fn friends_page(&mut self) -> PageGate {
        if self.auth_cookie.is_none() {
            return PageGate::Stop; // signed out mid-fetch
        }
        if !self.limiter.allow_own("friends_page", FRIENDS_PAGES_PER_MIN) {
            return PageGate::Wait;
        }
        PageGate::Go(self.client.clone(), self.cookie_header())
    }

    pub fn login_status(&self) -> LoginStatus {
        LoginStatus { logged_in: self.username.is_some(), username: self.username.clone() }
    }

    /// Validate a restored cookie on startup (populates the username, or clears
    /// the session if the cookie is no longer valid).
    pub fn restore(&mut self) {
        if self.auth_cookie.is_none() {
            return;
        }
        match self.fetch_current_user() {
            Ok(true) => log::info!("VRChat: restored session as {:?}", self.username),
            Ok(false) => {
                log::info!("VRChat: stored session no longer valid; clearing");
                self.clear();
            }
            Err(e) => log::warn!("VRChat: couldn't validate session ({e}); keeping cookie"),
        }
    }

    pub fn login(&mut self, username: &str, password: &str) -> LoginOutcome {
        let creds = format!("{}:{}", urlencoding::encode(username), urlencoding::encode(password));
        let basic = base64::engine::general_purpose::STANDARD.encode(creds);
        let resp = match self.client.get(format!("{API}/auth/user")).header("Authorization", format!("Basic {basic}")).send() {
            Ok(r) => r,
            Err(e) => return LoginOutcome::Failed { message: net_error(e) },
        };
        self.capture_cookies(&resp);
        self.outcome_from_auth_user(resp)
    }

    pub fn verify_2fa(&mut self, method: &str, code: &str) -> LoginOutcome {
        // requiresTwoFactorAuth uses e.g. "totp"/"emailOtp"/"otp"; the verify
        // path is lowercase.
        let m = method.to_lowercase();
        let resp = match self
            .client
            .post(format!("{API}/auth/twofactorauth/{m}/verify"))
            .header("Cookie", self.cookie_header())
            .json(&serde_json::json!({ "code": code }))
            .send()
        {
            Ok(r) => r,
            Err(e) => return LoginOutcome::Failed { message: net_error(e) },
        };
        self.capture_cookies(&resp);
        let verified = resp.json::<Value>().ok().and_then(|b| b.get("verified").and_then(Value::as_bool)).unwrap_or(false);
        if !verified {
            return LoginOutcome::Failed { message: "Invalid 2FA code".to_string() };
        }
        self.persist_cookies();
        match self.fetch_current_user() {
            Ok(true) => LoginOutcome::LoggedIn { username: self.username.clone().unwrap_or_default() },
            _ => LoginOutcome::Failed { message: "Verified, but couldn't load your profile".to_string() },
        }
    }

    pub fn logout(&mut self) {
        self.clear();
    }

    // --- internals ---

    fn outcome_from_auth_user(&mut self, resp: Response) -> LoginOutcome {
        let body: Value = match resp.json() {
            Ok(b) => b,
            Err(e) => return LoginOutcome::Failed { message: net_error(e) },
        };
        if let Some(methods) = body.get("requiresTwoFactorAuth").and_then(Value::as_array) {
            // The temporary auth cookie is set now; keep it for the verify step.
            self.persist_cookies();
            let methods = methods.iter().filter_map(|m| m.as_str().map(str::to_string)).collect();
            return LoginOutcome::Needs2fa { methods };
        }
        if let (Some(id), Some(name)) = (body.get("id").and_then(Value::as_str), body.get("displayName").and_then(Value::as_str)) {
            self.user_id = Some(id.to_string());
            self.username = Some(name.to_string());
            self.observe_user(&body);
            self.persist_cookies();
            return LoginOutcome::LoggedIn { username: name.to_string() };
        }
        let msg = body
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Login failed — check your username and password")
            .to_string();
        LoginOutcome::Failed { message: msg }
    }

    /// GET /auth/user with the stored cookie. Returns Ok(true) if a valid user
    /// was loaded, Ok(false) if the session is invalid / needs re-login.
    fn fetch_current_user(&mut self) -> Result<bool, String> {
        let resp = self
            .client
            .get(format!("{API}/auth/user"))
            .header("Cookie", self.cookie_header())
            .send()
            .map_err(net_error)?;
        self.capture_cookies(&resp);
        let body: Value = resp.json().map_err(net_error)?;
        if body.get("requiresTwoFactorAuth").is_some() {
            return Ok(false); // cookie expired / 2FA needed again
        }
        match (body.get("id").and_then(Value::as_str), body.get("displayName").and_then(Value::as_str)) {
            (Some(id), Some(name)) => {
                self.user_id = Some(id.to_string());
                self.username = Some(name.to_string());
                self.observe_user(&body);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn cookie_header(&self) -> String {
        let mut parts = Vec::new();
        if let Some(a) = &self.auth_cookie {
            parts.push(format!("auth={a}"));
        }
        if let Some(t) = &self.two_factor_cookie {
            parts.push(format!("twoFactorAuth={t}"));
        }
        parts.join("; ")
    }

    fn capture_cookies(&mut self, resp: &Response) {
        for hv in resp.headers().get_all(SET_COOKIE) {
            let Ok(s) = hv.to_str() else { continue };
            let Some((name, rest)) = s.split_once('=') else { continue };
            let value = rest.split(';').next().unwrap_or("").to_string();
            match name.trim() {
                "auth" => self.auth_cookie = Some(value),
                "twoFactorAuth" => self.two_factor_cookie = Some(value),
                _ => {}
            }
        }
    }

    // --- keyring-backed cookie storage ---

    fn persist_cookies(&self) {
        store_secret(KEY_AUTH, self.auth_cookie.as_deref());
        store_secret(KEY_2FA, self.two_factor_cookie.as_deref());
    }

    fn load_cookies(&mut self) {
        self.auth_cookie = load_secret(KEY_AUTH);
        self.two_factor_cookie = load_secret(KEY_2FA);
    }

    fn clear(&mut self) {
        self.auth_cookie = None;
        self.two_factor_cookie = None;
        self.user_id = None;
        self.username = None;
        self.status = None;
        self.status_description = None;
        store_secret(KEY_AUTH, None);
        store_secret(KEY_2FA, None);
    }
}

fn net_error(e: reqwest::Error) -> String {
    format!("Network error: {e}")
}

/// Whitelist the message type so it can't be turned into an arbitrary path.
/// "message" = invite messages (sent with an invite), "response" = replies to
/// an invite, "requestResponse" = replies to an invite request.
fn message_kind(kind: &str) -> &'static str {
    match kind {
        "requestResponse" => "requestResponse",
        "response" => "response",
        _ => "message",
    }
}

/// Parse invite messages from either the list (GET) or single-slot (PUT) shape.
fn parse_messages(v: Value) -> Vec<InviteMessage> {
    let items = match v {
        Value::Array(a) => a,
        obj @ Value::Object(_) => vec![obj],
        _ => Vec::new(),
    };
    let mut out: Vec<InviteMessage> = items
        .iter()
        .filter_map(|m| {
            let slot = m.get("slot").and_then(Value::as_u64)? as u32;
            Some(InviteMessage {
                slot,
                message: m.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                can_update: m.get("canBeUpdated").and_then(Value::as_bool).unwrap_or(true),
                cooldown_minutes: m.get("remainingCooldownMinutes").and_then(Value::as_u64).unwrap_or(0) as u32,
            })
        })
        .collect();
    out.sort_by_key(|m| m.slot);
    out
}

const FRIENDS_PAGE_SIZE: usize = 100; // VRChat's max `n`
/// Pages per bucket (online / offline) before we stop: 50 × 100 = 5000 friends.
const FRIENDS_MAX_PAGES: usize = 50;
/// Pause between page requests, so a big list isn't fetched in a tight burst.
const FRIENDS_PAGE_DELAY: Duration = Duration::from_millis(750);
/// Each page counts against its own per-minute limiter bucket.
const FRIENDS_PAGES_PER_MIN: usize = 30;
/// Give up waiting for a page slot after this long.
const FRIENDS_PAGE_WAIT_MAX: Duration = Duration::from_secs(120);

enum PageGate {
    Go(Client, String),
    Wait,
    Stop,
}

/// Wait (politely) for permission to fetch the next page.
fn next_page_slot(api: &SharedApi) -> Option<(Client, String)> {
    let deadline = Instant::now() + FRIENDS_PAGE_WAIT_MAX;
    loop {
        match api.lock().unwrap().friends_page() {
            PageGate::Go(client, cookie) => return Some((client, cookie)),
            PageGate::Stop => return None,
            PageGate::Wait if Instant::now() >= deadline => {
                log::warn!("VRChat: friends fetch rate-limited for too long; stopping early");
                return None;
            }
            PageGate::Wait => std::thread::sleep(Duration::from_secs(2)),
        }
    }
}

/// Fetch the full friends list — every page of both the online and offline
/// buckets (VRChat caps each page at n=100), paced and rate-limited per page,
/// up to `FRIENDS_MAX_PAGES` per bucket. The Api lock is only held briefly per
/// page, never across a network call. `None` if the fetch couldn't start
/// (signed out / rate-limited); otherwise whatever was fetched.
pub fn fetch_friends(api: &SharedApi) -> Option<Vec<Friend>> {
    if !api.lock().unwrap().begin_friends_fetch() {
        return None;
    }
    let mut out: Vec<Friend> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut first = true;
    'buckets: for offline in [false, true] {
        for page in 0..FRIENDS_MAX_PAGES {
            if !first {
                std::thread::sleep(FRIENDS_PAGE_DELAY);
            }
            first = false;
            let Some((client, cookie)) = next_page_slot(api) else { break 'buckets };
            let offset = page * FRIENDS_PAGE_SIZE;
            let url = format!("{API}/auth/user/friends?n={FRIENDS_PAGE_SIZE}&offset={offset}&offline={offline}");
            let resp = match client.get(url).header("Cookie", cookie).send() {
                Ok(r) => r,
                Err(e) => {
                    log::warn!("VRChat: friends page failed: {e}");
                    break 'buckets;
                }
            };
            if !resp.status().is_success() {
                // 401 (session gone), 429 (slow down), …: don't keep hammering.
                log::warn!("VRChat: friends page returned {}; stopping", resp.status());
                break 'buckets;
            }
            let Ok(arr) = resp.json::<Vec<Value>>() else { break 'buckets };
            let n = arr.len();
            for f in arr {
                if let (Some(id), Some(name)) =
                    (f.get("id").and_then(Value::as_str), f.get("displayName").and_then(Value::as_str))
                {
                    if seen.insert(id.to_string()) {
                        out.push(Friend { id: id.to_string(), display_name: name.to_string() });
                    }
                }
            }
            if n < FRIENDS_PAGE_SIZE {
                continue 'buckets; // last page of this bucket
            }
            if page + 1 == FRIENDS_MAX_PAGES {
                log::warn!("VRChat: friends list hit the {FRIENDS_MAX_PAGES}-page cap; the rest is skipped");
            }
        }
    }
    out.sort_by(|a, b| a.display_name.to_lowercase().cmp(&b.display_name.to_lowercase()));
    Some(out)
}

// Wrap keyring so a missing/locked Secret Service degrades gracefully (the
// session just won't persist across restarts).
fn keyring_entry(key: &str) -> Option<keyring::Entry> {
    match keyring::Entry::new(KEYRING_SERVICE, key) {
        Ok(e) => Some(e),
        Err(e) => {
            log::warn!("keyring unavailable ({e}); VRChat session won't persist");
            None
        }
    }
}

fn store_secret(key: &str, value: Option<&str>) {
    let Some(entry) = keyring_entry(key) else { return };
    let r = match value {
        Some(v) => entry.set_password(v),
        None => entry.delete_credential(),
    };
    if let Err(e) = r {
        // delete of a non-existent entry is fine; log others at debug.
        log::debug!("keyring {key}: {e}");
    }
}

fn load_secret(key: &str) -> Option<String> {
    keyring_entry(key)?.get_password().ok()
}

/// Thread-safe handle managed by Tauri.
pub type SharedApi = std::sync::Arc<Mutex<Api>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_kinds_are_whitelisted() {
        assert_eq!(message_kind("message"), "message");
        assert_eq!(message_kind("response"), "response");
        assert_eq!(message_kind("requestResponse"), "requestResponse");
        assert_eq!(message_kind("../../auth/user"), "message");
    }

    #[test]
    fn status_is_read_from_user_objects() {
        let mut api = Api {
            client: Client::new(),
            auth_cookie: None,
            two_factor_cookie: None,
            user_id: None,
            username: None,
            status: None,
            status_description: None,
            limiter: RateLimiter::default(),
        };
        api.observe_user(&serde_json::json!({ "status": "ask me", "statusDescription": "zzz" }));
        assert_eq!(api.observed_status(), (Some("ask me".into()), Some("zzz".into())));
        api.observe_user(&serde_json::json!({ "status": "busy" }));
        assert_eq!(api.observed_status(), (Some("busy".into()), Some("zzz".into())), "missing fields are kept");
    }

    #[test]
    fn status_bucket_caps_at_six_per_minute() {
        let mut l = RateLimiter::default();
        let ok = (0..10).filter(|_| l.allow("status", 6)).count();
        assert_eq!(ok, 6);
    }
}
