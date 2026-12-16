// VRChat automation engine: auto-accept invite requests, the sleep auto-reply
// to invites / invite requests, and the status automations (player count +
// sleep phase). The decisions themselves live in `vrchat_sleep`.
//
// Anti-spam by design: we do NOT poll the VRChat API for state. Invite requests
// arrive in real time over the pipeline websocket; the current world / instance /
// player count come from the log watcher. The only API calls are the actions
// themselves (invite, respond, hide notification, set status), each rate-limited,
// plus, before a reply / accept with a message, loading that message type's list
// (cached 5 min) and repairing the slot if its text changed; when it can't be,
// the reply goes out without a message (see `vrchat_reply_slot`).
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::header::USER_AGENT;
use tungstenite::http::HeaderValue;
use tungstenite::Message;

use nemurixr_core::config::{ReplySlotConfig, VrcStatus};
use nemurixr_core::state::ReplyWarning;

use crate::activity::{Category, Level};
use crate::vrchat_api::{Api, SharedApi};
use crate::vrchat_reply_slot::{self as reply_slot, NoSlot, Others, Plan};
use crate::vrchat_sleep::{
    admit, decide, player_count_status, Handled, InviteAction, InviteCtx, NotifKind, Observed, StatusController,
    StatusInputs, StatusPush,
};
use crate::Engine;

const UA: &str = concat!("NemuriXR/", env!("CARGO_PKG_VERSION"), " (https://github.com/eidenz/nemurixr)");

/// Pipeline reconnect backoff: starts here, doubles per failed attempt…
const RECONNECT_MIN: Duration = Duration::from_secs(5);
/// …up to this cap.
const RECONNECT_MAX: Duration = Duration::from_secs(5 * 60);
/// A connection that stayed up this long counts as healthy (resets the backoff).
const HEALTHY_AFTER: Duration = Duration::from_secs(60);

pub fn spawn(engine: Arc<Mutex<Engine>>, api: SharedApi) {
    spawn_pipeline(engine.clone(), api.clone());
    spawn_status_automation(engine.clone(), api.clone());
    spawn_friends_refresh(engine, api);
}

// ---- friends cache (for join notifications' "friends only" filter) ---------

/// Keep the engine's friend set fresh while signed in (re-fetched every ~6 h,
/// cleared on sign-out). Grabs the client+cookie under a brief lock, then fetches
/// lock-free (the list can be large), like the friends picker does.
fn spawn_friends_refresh(engine: Arc<Mutex<Engine>>, api: SharedApi) {
    std::thread::spawn(move || {
        let mut last_fetch: Option<std::time::Instant> = None;
        loop {
            let logged_in = api.lock().unwrap().login_status().logged_in;
            if !logged_in {
                if last_fetch.take().is_some() {
                    engine.lock().unwrap().set_friends(None);
                }
            } else if last_fetch.is_none_or(|t| t.elapsed() > Duration::from_secs(6 * 60 * 60)) {
                if let Some(list) = crate::vrchat_api::fetch_friends(&api) {
                    engine.lock().unwrap().set_friends(Some(list));
                    last_fetch = Some(std::time::Instant::now());
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

// ---- pipeline websocket → auto-accept / auto-reply --------------------------------------

/// Next reconnect delay: double, capped at `RECONNECT_MAX`.
fn next_backoff(d: Duration) -> Duration {
    (d * 2).min(RECONNECT_MAX)
}

/// The pipeline reports a bad/expired session as `{"err": "..."}`.
fn pipeline_auth_error(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("err").and_then(Value::as_str).map(str::to_lowercase))
        .is_some_and(|e| e.contains("auth") || e.contains("session"))
}

fn spawn_pipeline(engine: Arc<Mutex<Engine>>, api: SharedApi) {
    std::thread::spawn(move || {
        let mut backoff = RECONNECT_MIN;
        // The session token the pipeline rejected: don't retry it — wait until
        // the user signs in again (a new token) instead.
        let mut rejected: Option<String> = None;
        // Notifications already acted on (kept across reconnects).
        let mut handled = Handled::default();
        loop {
            let Some(token) = api.lock().unwrap().auth_token() else {
                // Not logged in yet; wait and re-check.
                rejected = None;
                std::thread::sleep(Duration::from_secs(10));
                continue;
            };
            if rejected.as_deref() == Some(token.as_str()) {
                std::thread::sleep(Duration::from_secs(30));
                continue;
            }
            let url = format!("wss://pipeline.vrchat.cloud/?authToken={token}");
            let req = match url.as_str().into_client_request() {
                Ok(mut r) => {
                    r.headers_mut().insert(USER_AGENT, HeaderValue::from_static(UA));
                    r
                }
                Err(e) => {
                    log::warn!("VRChat pipeline bad request: {e}");
                    std::thread::sleep(backoff);
                    backoff = next_backoff(backoff);
                    continue;
                }
            };
            let mut auth_failed = false;
            match tungstenite::connect(req) {
                Ok((mut socket, _)) => {
                    log::info!("VRChat pipeline connected");
                    let connected_at = Instant::now();
                    loop {
                        match socket.read() {
                            Ok(Message::Text(txt)) => {
                                if pipeline_auth_error(txt.as_str()) {
                                    auth_failed = true;
                                    break;
                                }
                                handle_message(txt.as_str(), &engine, &api, &mut handled);
                            }
                            Ok(Message::Close(_)) => break,
                            Ok(_) => {} // ping/pong/binary — tungstenite auto-pongs
                            Err(e) => {
                                log::debug!("VRChat pipeline read ended: {e}");
                                break;
                            }
                        }
                    }
                    if connected_at.elapsed() >= HEALTHY_AFTER {
                        backoff = RECONNECT_MIN;
                    }
                    if !auth_failed {
                        log::info!("VRChat pipeline disconnected; reconnecting in {}s", backoff.as_secs());
                    }
                }
                Err(tungstenite::Error::Http(resp)) if matches!(resp.status().as_u16(), 401 | 403) => auth_failed = true,
                Err(e) => log::warn!("VRChat pipeline connect failed: {e}; retrying in {}s", backoff.as_secs()),
            }
            if auth_failed {
                log::warn!("VRChat pipeline: session rejected; not reconnecting until you sign in again");
                engine.lock().unwrap().record(
                    Category::Vrchat,
                    Level::Warning,
                    "VRChat rejected the sign-in: invites and status changes are left alone until you sign in again",
                );
                rejected = Some(token);
                backoff = RECONNECT_MIN;
                continue;
            }
            std::thread::sleep(backoff);
            backoff = next_backoff(backoff);
        }
    });
}

/// A pipeline message's `content`: a JSON-encoded string (how notifications
/// arrive) or, defensively, an inline object.
fn pipeline_content(msg: &Value) -> Option<Value> {
    match msg.get("content")? {
        Value::String(s) => serde_json::from_str(s).ok(),
        v @ Value::Object(_) => Some(v.clone()),
        _ => None,
    }
}

fn handle_message(text: &str, engine: &Arc<Mutex<Engine>>, api: &SharedApi, handled: &mut Handled) {
    let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
    match msg.get("type").and_then(Value::as_str) {
        Some("notification") => {}
        Some("user-update") => {
            // Our own profile changed (e.g. you set a status in-game): keep the
            // observed status current so the status automations don't fight it.
            if let Some(user) = pipeline_content(&msg).and_then(|c| c.get("user").cloned()) {
                api.lock().unwrap().observe_user(&user);
            }
            return;
        }
        _ => return,
    }
    let Some(notif) = pipeline_content(&msg) else { return };
    let Some(kind) = notif.get("type").and_then(Value::as_str).and_then(NotifKind::from_type) else { return };
    let (Some(id), Some(sender)) =
        (notif.get("id").and_then(Value::as_str), notif.get("senderUserId").and_then(Value::as_str))
    else {
        return;
    };
    // Friendlier than the user id when VRChat includes it.
    let name = notif.get("senderUsername").and_then(Value::as_str).unwrap_or(sender);
    respond(engine, api, handled, kind, id, sender, name);
}

/// Handle an incoming invite / invite request: auto-accept, sleep auto-reply,
/// decline message or nothing (see `vrchat_sleep::decide` for the order), at
/// most once per notification.
fn respond(
    engine: &Arc<Mutex<Engine>>,
    api: &SharedApi,
    handled: &mut Handled,
    kind: NotifKind,
    notif_id: &str,
    sender: &str,
    sender_name: &str,
) {
    // Decide against a quick snapshot, then drop the engine lock before any
    // network call.
    let (action, others) = {
        let g = engine.lock().unwrap();
        let ctx = InviteCtx {
            phase: g.state.sleep_phase,
            player_count: g.state.player_count,
            instance: g.vrchat_instance.as_deref(),
            auto_accept: &g.config.vrchat.auto_accept,
            auto_reply: &g.config.vrchat.sleep_auto_reply,
        };
        let action = decide(kind, sender, &ctx);
        // The other replies sharing this reply's slots, which it must leave alone.
        let others = match &action {
            InviteAction::SleepReply(r) | InviteAction::Decline(r) => Others::of(&g.config.vrchat, r.target),
            InviteAction::Accept { message: Some(r), .. } => Others::of(&g.config.vrchat, r.target),
            _ => Others::default(),
        };
        (action, others)
    };
    let action = admit(handled, notif_id, sender, action, Instant::now());
    let what = match kind {
        NotifKind::Invite => "invite",
        NotifKind::RequestInvite => "invite request",
    };

    // Do the network action, then drop the api lock before touching the engine.
    // `slotted`: for an action that went out and was meant to carry a message,
    // whether it did — `Some(why)` when it went out without one.
    let mut slotted: Option<(ReplySlotConfig, Option<NoSlot>, String)> = None;
    let (notice, failure) = {
        let mut a = api.lock().unwrap();
        match action {
            InviteAction::Accept { instance, message } => {
                let (slot, why) = match &message {
                    Some(want) => split(resolve_slot(&mut a, want, &others)),
                    None => (None, None),
                };
                match a.invite_user(sender, &instance, slot) {
                    Ok(()) => {
                        a.hide_notification(notif_id);
                        log::info!("auto-accepted invite request from {sender}");
                        let bare = why.is_some();
                        if let Some(want) = message {
                            let lead = format!("Accepted {sender_name}'s invite request without your invite message");
                            slotted = Some((want, why, lead));
                        }
                        let notice = if bare {
                            format!("Accepted invite from {sender_name} (without your message)")
                        } else {
                            format!("Accepted invite from {sender_name}")
                        };
                        (Some(notice), None)
                    }
                    Err(e) => (None, Some(format!("Couldn't accept {sender_name}'s invite request: {e}"))),
                }
            }
            InviteAction::SleepReply(want) => {
                let (slot, why) = split(resolve_slot(&mut a, &want, &others));
                match a.respond_invite(notif_id, slot) {
                    Ok(()) => {
                        a.hide_notification(notif_id);
                        log::info!("sleep auto-reply sent to {sender}'s {what}{}", if slot.is_none() { " without a message" } else { "" });
                        slotted = Some((want, why, format!("Replied to {sender_name}'s {what} without a message")));
                        (Some(format!("Replied to {sender_name}'s {what} (asleep)")), None)
                    }
                    Err(e) => (None, Some(format!("Couldn't reply to {sender_name}'s {what}: {e}"))),
                }
            }
            InviteAction::Decline(want) => {
                let (slot, why) = split(resolve_slot(&mut a, &want, &others));
                match a.respond_invite(notif_id, slot) {
                    Ok(()) => {
                        a.hide_notification(notif_id);
                        log::info!("declined invite request from {sender} {}", if slot.is_none() { "without a message" } else { "with a message" });
                        slotted = Some((want, why, format!("Declined {sender_name}'s invite request without a message")));
                        (Some(format!("Declined invite from {sender_name}")), None)
                    }
                    Err(e) => (None, Some(format!("Couldn't decline {sender_name}'s invite request: {e}"))),
                }
            }
            InviteAction::Ignore => (None, None),
        }
    };
    let mut g = engine.lock().unwrap();
    let mut warned = false;
    match slotted {
        // Went out without its message: say why, and when a slot frees up
        // (replaces this reply type's previous warning). Signed out mid-way
        // isn't a slot problem worth a warning.
        Some((want, Some(why), lead)) if why != NoSlot::NotSignedIn => {
            let message = format!("{lead}: {}", why.describe(&want));
            g.record(Category::Vrchat, Level::Warning, message.clone());
            warned = true;
            g.set_reply_warning(ReplyWarning {
                target: want.target,
                message,
                at: reply_slot::unix_now(),
                slot_free_at: why.editable_at().map(|t| reply_slot::unix_at(t, Instant::now())),
            })
        }
        // Went out with its message: whatever was wrong with its slot is fixed.
        Some((want, None, _)) => g.clear_reply_warning(want.target),
        _ => {}
    }
    match notice {
        Some(msg) if warned => g.toast(msg),
        Some(msg) => g.notify(Category::Vrchat, msg),
        None => {}
    }
    if let Some(text) = failure {
        g.record(Category::Vrchat, Level::Warning, text);
    }
}

fn split(r: Result<u32, NoSlot>) -> (Option<u32>, Option<NoSlot>) {
    match r {
        Ok(slot) => (Some(slot), None),
        Err(why) => (None, Some(why)),
    }
}

/// The slot `want`'s message can go out with, once it's confirmed to say the
/// configured text (repaired first if needed). `Err` = no such slot: like
/// OyasumiVR, send without a message rather than with text you didn't choose.
fn resolve_slot(a: &mut Api, want: &ReplySlotConfig, others: &Others) -> Result<u32, NoSlot> {
    let ready = a.ensure_reply_slot(want, others).inspect_err(|why| {
        log::warn!("{:?}: sending without a message (not unchecked text): {}", want.target, why.describe(want));
    })?;
    match ready.plan {
        Plan::Unchecked { slot } => log::info!("{:?}: no text set; sending slot {} as it is", want.target, slot + 1),
        Plan::UseMatching { slot } => {
            log::info!("{:?}: slot {} no longer has the text; slot {} does", want.target, want.slot + 1, slot + 1)
        }
        Plan::RepairPreferred { slot } => log::info!("{:?}: slot {} had changed; wrote the text back", want.target, slot + 1),
        Plan::WriteOther { slot } => log::info!(
            "{:?}: slot {} had changed and can't be edited yet; wrote the text into slot {}",
            want.target,
            want.slot + 1,
            slot + 1
        ),
        Plan::UsePreferred { .. } | Plan::Blocked { .. } => {}
    }
    Ok(ready.slot)
}

// ---- status automations (player count + sleep phase) -----------------------

/// One loop drives both status automations, so they never fight: each tick
/// works out the status the player-count automation and the sleep status want
/// (by the configured priority) and pushes only what changed.
fn spawn_status_automation(engine: Arc<Mutex<Engine>>, api: SharedApi) {
    std::thread::spawn(move || {
        let mut ctl = StatusController::default();
        let mut signed_in = false;
        loop {
            std::thread::sleep(Duration::from_secs(3));
            let (logged_in, observed) = {
                let a = api.lock().unwrap();
                let (status, description) = a.observed_status();
                (a.user_id.is_some(), Observed { status, description })
            };
            {
                let mut g = engine.lock().unwrap();
                g.state.vrchat_status = observed.status.clone();
                g.state.vrchat_status_description = observed.description.clone();
            }
            if !logged_in {
                if signed_in {
                    ctl.signed_out();
                    engine.lock().unwrap().clear_reply_warnings();
                    signed_in = false;
                }
                continue;
            }
            signed_in = true;
            // Outside the engine lock: it scans /proc for the VRChat process.
            let in_game = crate::vrchat::vrchat_running();
            let push = {
                let g = engine.lock().unwrap();
                let phase = g.state.sleep_phase;
                let pc = player_count_status(
                    &g.config.vrchat.status_automations,
                    g.state.vrchat_world.is_some(),
                    phase,
                    g.state.player_count,
                );
                let inputs = StatusInputs { phase, cfg: &g.config.vrchat.sleep_status, player_count: pc, observed: &observed, in_game };
                ctl.tick(&inputs, Instant::now())
            };
            let Some(push) = push else { continue };
            let status = push.status.map(VrcStatus::api_str);
            let ok = api.lock().unwrap().set_status(status, push.description.as_deref());
            ctl.settle(ok, Instant::now());
            if ok {
                let text = status_notice(&push);
                log::info!("status automation -> {text}");
                engine.lock().unwrap().notify(Category::Vrchat, text);
            }
        }
    });
}

/// "Status → Busy · Sleeping zzz" for the toast.
fn status_notice(p: &StatusPush) -> String {
    let status = p.status.map(|s| match s {
        VrcStatus::JoinMe => "Join Me",
        VrcStatus::Active => "Active",
        VrcStatus::AskMe => "Ask Me",
        VrcStatus::Busy => "Busy",
    });
    match (status, p.description.as_deref()) {
        (Some(s), Some("")) => format!("Status → {s} · description cleared"),
        (Some(s), Some(d)) => format!("Status → {s} · {d}"),
        (Some(s), None) => format!("Status → {s}"),
        (None, Some("")) => "Status description cleared".to_string(),
        (None, Some(d)) => format!("Status description → {d}"),
        (None, None) => "Status unchanged".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut d = RECONNECT_MIN;
        let mut seen = vec![d];
        for _ in 0..10 {
            d = next_backoff(d);
            seen.push(d);
        }
        assert_eq!(seen[1], Duration::from_secs(10));
        assert_eq!(*seen.last().unwrap(), RECONNECT_MAX);
        assert!(seen.windows(2).all(|w| w[1] >= w[0]));
    }

    #[test]
    fn recognises_pipeline_auth_errors() {
        assert!(pipeline_auth_error(r#"{"err":"authToken doesn't correspond with an active session"}"#));
        assert!(!pipeline_auth_error(r#"{"type":"notification","content":"{}"}"#));
        assert!(!pipeline_auth_error("not json"));
    }

    #[test]
    fn reads_pipeline_content_as_string_or_object() {
        let m: Value = serde_json::from_str(r#"{"type":"notification","content":"{\"type\":\"invite\",\"id\":\"not_1\"}"}"#).unwrap();
        assert_eq!(pipeline_content(&m).unwrap()["id"], "not_1");
        let m: Value = serde_json::from_str(r#"{"type":"user-update","content":{"user":{"status":"busy"}}}"#).unwrap();
        assert_eq!(pipeline_content(&m).unwrap()["user"]["status"], "busy");
        let m: Value = serde_json::from_str(r#"{"type":"notification","content":"not json"}"#).unwrap();
        assert!(pipeline_content(&m).is_none());
    }

    #[test]
    fn status_notices_read_naturally() {
        let p = StatusPush { status: Some(VrcStatus::Busy), description: Some("Sleeping zzz".into()) };
        assert_eq!(status_notice(&p), "Status → Busy · Sleeping zzz");
        let p = StatusPush { status: Some(VrcStatus::AskMe), description: None };
        assert_eq!(status_notice(&p), "Status → Ask Me");
        let p = StatusPush { status: None, description: Some(String::new()) };
        assert_eq!(status_notice(&p), "Status description cleared");
    }

    #[test]
    fn no_slot_means_sending_without_a_message_for_every_reason() {
        assert_eq!(split(Ok(4)), (Some(4), None));
        for why in [
            NoSlot::Blocked { editable_at: None },
            NoSlot::LoadFailed("VRChat returned 429 Too Many Requests".into()),
            NoSlot::WriteFailed { slot: 2, error: "timeout".into() },
            NoSlot::Rewritten { slot: 2, stored: "****".into() },
            NoSlot::NotSignedIn,
        ] {
            assert_eq!(split(Err(why.clone())), (None, Some(why)));
        }
    }

    #[test]
    fn user_agent_tracks_the_crate_version() {
        assert!(UA.starts_with(&format!("NemuriXR/{} ", env!("CARGO_PKG_VERSION"))));
    }
}
