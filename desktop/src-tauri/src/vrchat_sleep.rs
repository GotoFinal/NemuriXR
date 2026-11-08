// The decision logic behind the VRChat sleep automations, kept free of I/O so
// it can be unit-tested:
//
// - `StatusController`: which status / description to push for the current
//   sleep phase, combined with the player-count status automation, plus
//   restore-on-wake. It is edge-triggered: a field is only pushed when the value
//   we want changes (and isn't already in place), so a status you set by hand
//   is never fought over, and a failed push is retried a few times, spaced out.
// - `decide`: what to do with an incoming `invite` / `requestInvite`
//   notification (auto-accept, sleep auto-reply, auto-accept's decline
//   message, or nothing), and `Handled`, which keeps that to once per
//   notification and spaces out replies to the same sender.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use nemurixr_core::config::{
    normalize_invite_message, sanitize_status_description, AutoAcceptConfig, ListMode, ReplySlotConfig, ReplyTarget,
    SleepAutoReplyConfig, SleepStatusConfig, StatusPriority, VrcStatus, MAX_MESSAGE_SLOT,
};
use nemurixr_core::SleepPhase;

// ---- status ---------------------------------------------------------------

/// The account's current status as far as we know (API values).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observed {
    pub status: Option<String>,
    pub description: Option<String>,
}

pub struct StatusInputs<'a> {
    pub phase: SleepPhase,
    pub cfg: &'a SleepStatusConfig,
    /// What the player-count automation wants right now (`None` = it's off,
    /// not in a world, or outside its "only when sleep mode" window).
    pub player_count: Option<VrcStatus>,
    pub observed: &'a Observed,
    /// VRChat is running. No status is pushed while it isn't.
    pub in_game: bool,
}

/// One `PUT /users/{id}`: each `None` field is left out of the request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusPush {
    pub status: Option<VrcStatus>,
    pub description: Option<String>,
}

impl StatusPush {
    fn is_empty(&self) -> bool {
        self.status.is_none() && self.description.is_none()
    }
}

/// What the account had before the sleep automation changed it tonight.
#[derive(Clone, Debug, Default)]
struct Before {
    status: Option<String>,
    description: Option<String>,
    status_changed: bool,
    description_changed: bool,
}

/// What to put back on waking (the lowest-priority layer while Awake).
#[derive(Clone, Debug, Default, PartialEq)]
struct Restore {
    status: Option<VrcStatus>,
    description: Option<String>,
}

/// Wait this long before retrying a push that failed…
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// …and give up on that value after this many attempts.
pub const MAX_ATTEMPTS: u32 = 3;

#[derive(Default)]
pub struct StatusController {
    last_phase: Option<SleepPhase>,
    /// A Prepare/Sleep phase has happened since launch. Awake's own values are
    /// applied on waking up, not when the app starts.
    seen_sleep: bool,
    /// The per-field values we last acted on (pushed, or found already set).
    /// `None` = no automation wanted that field, so the next value is pushed.
    target_status: Option<VrcStatus>,
    target_description: Option<String>,
    /// What our last successful pushes set.
    set_status: Option<VrcStatus>,
    set_description: Option<String>,
    before: Option<Before>,
    restore: Option<Restore>,
    /// The push handed out by `tick`, awaiting `settle`, with the full targets.
    pending: Option<(StatusPush, Option<VrcStatus>, Option<String>)>,
    retry_at: Option<Instant>,
    failures: u32,
}

impl StatusController {
    /// Decide what (if anything) to push now. Every returned push must be
    /// followed by `settle` with its outcome.
    pub fn tick(&mut self, inp: &StatusInputs, now: Instant) -> Option<StatusPush> {
        let phase = inp.phase;
        if self.last_phase != Some(phase) {
            if phase == SleepPhase::Awake {
                // Waking (not the first tick after launch): line up the restore.
                let before = self.before.take();
                self.restore = if self.last_phase.is_some() { before.map(|b| self.restore_from(b, inp.observed)) } else { None };
            } else {
                self.seen_sleep = true;
                self.restore = None;
            }
            self.last_phase = Some(phase);
            self.retry_at = None;
            self.failures = 0;
        }
        if self.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        // Like OyasumiVR, never change the status while not in VRChat: it would
        // silently change what the user logs in with later. Phases are still
        // tracked above; whatever the current phase wants is pushed once VRChat
        // is running again (the target only advances when something is pushed).
        if !inp.in_game {
            return None;
        }

        let cfg = inp.cfg;
        let sleep_layer = cfg.enabled && (phase != SleepPhase::Awake || self.seen_sleep);
        let explicit = sleep_layer.then(|| cfg.for_phase(phase));
        let explicit_status = explicit.and_then(|p| p.status);
        let explicit_desc = explicit.and_then(|p| p.description.as_deref()).map(sanitize_status_description);
        let restore = (phase == SleepPhase::Awake && cfg.enabled && cfg.restore_on_wake)
            .then(|| self.restore.clone())
            .flatten()
            .unwrap_or_default();

        // Status: the phase's value vs the player-count automation by priority,
        // then (while Awake) the restored value. Description: only the sleep
        // automation sets it.
        let (status, from_sleep) = match cfg.priority {
            StatusPriority::SleepWins => explicit_status.map(|s| (s, true)).or(inp.player_count.map(|s| (s, false))),
            StatusPriority::PlayerCountWins => inp.player_count.map(|s| (s, false)).or(explicit_status.map(|s| (s, true))),
        }
        .or(restore.status.map(|s| (s, true)))
        .map_or((None, false), |(s, f)| (Some(s), f));
        let description = explicit_desc.or(restore.description);

        let mut push = StatusPush::default();
        if status != self.target_status {
            push.status = status.filter(|s| inp.observed.status.as_deref() != Some(s.api_str()));
        }
        if description != self.target_description {
            push.description = description.clone().filter(|d| inp.observed.description.as_ref() != Some(d));
        }

        if push.is_empty() {
            self.target_status = status;
            self.target_description = description;
            if phase == SleepPhase::Awake {
                self.restore = None; // nothing (left) to put back
            }
            return None;
        }

        // Remember what was there before the sleep automation first changes it
        // tonight, so waking can put it back.
        if phase != SleepPhase::Awake {
            let sleep_status = push.status.is_some() && from_sleep;
            let sleep_desc = push.description.is_some();
            if sleep_status || sleep_desc {
                let b = self.before.get_or_insert_with(|| Before {
                    status: inp.observed.status.clone(),
                    description: inp.observed.description.clone(),
                    ..Before::default()
                });
                b.status_changed |= sleep_status;
                b.description_changed |= sleep_desc;
            }
        }
        self.pending = Some((push.clone(), status, description));
        Some(push)
    }

    /// Report how the push from the last `tick` went.
    pub fn settle(&mut self, ok: bool, now: Instant) {
        let Some((push, status, description)) = self.pending.take() else { return };
        if ok {
            if push.status.is_some() {
                self.set_status = push.status;
            }
            if push.description.is_some() {
                self.set_description = push.description;
            }
            self.target_status = status;
            self.target_description = description;
            self.failures = 0;
            self.retry_at = None;
            if self.last_phase == Some(SleepPhase::Awake) {
                self.restore = None;
            }
            return;
        }
        self.failures += 1;
        if self.failures >= MAX_ATTEMPTS {
            log::warn!("VRChat status: giving up on {push:?} after {MAX_ATTEMPTS} attempts");
            self.target_status = status;
            self.target_description = description;
            self.failures = 0;
            self.retry_at = None;
        } else {
            self.retry_at = Some(now + RETRY_AFTER);
        }
    }

    /// Signed out: forget what we acted on, so signing back in re-applies.
    pub fn signed_out(&mut self) {
        self.target_status = None;
        self.target_description = None;
        self.pending = None;
        self.retry_at = None;
        self.failures = 0;
    }

    /// The values to put back on waking: only fields the sleep automation
    /// changed, that it can set, and that you didn't change yourself since.
    fn restore_from(&self, b: Before, now: &Observed) -> Restore {
        let untouched_status = now.status.is_none() || now.status.as_deref() == self.set_status.map(VrcStatus::api_str);
        let untouched_desc = now.description.is_none() || now.description == self.set_description;
        Restore {
            status: b.status.as_deref().and_then(VrcStatus::from_api).filter(|_| b.status_changed && untouched_status),
            description: b.description.filter(|_| b.description_changed && untouched_desc),
        }
    }
}

/// The player-count automation's wish (see `StatusInputs::player_count`).
pub fn player_count_status(
    sa: &nemurixr_core::config::StatusConfig,
    in_world: bool,
    phase: SleepPhase,
    players: u32,
) -> Option<VrcStatus> {
    if !sa.enabled || !in_world || (sa.only_when_sleep && !phase.is_active()) {
        return None;
    }
    Some(if players >= sa.player_limit { sa.at_or_above_status } else { sa.below_status })
}

// ---- invites --------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotifKind {
    /// Someone invited you to their instance.
    Invite,
    /// Someone asked you to invite them.
    RequestInvite,
}

impl NotifKind {
    pub fn from_type(t: &str) -> Option<Self> {
        match t {
            "invite" => Some(NotifKind::Invite),
            "requestInvite" => Some(NotifKind::RequestInvite),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum InviteAction {
    /// Auto-accept: invite the sender into `instance`, with the invite
    /// message's slot + text when that's on (checked like the replies).
    Accept { instance: String, message: Option<ReplySlotConfig> },
    /// Sleep auto-reply with this slot + text (the slot is checked against
    /// the text before replying; see `vrchat_reply_slot`).
    SleepReply(ReplySlotConfig),
    /// Auto-accept's decline message for requests it doesn't accept (checked
    /// the same way).
    Decline(ReplySlotConfig),
    Ignore,
}

pub struct InviteCtx<'a> {
    pub phase: SleepPhase,
    pub player_count: u32,
    /// The instance we're in, if known (needed to accept).
    pub instance: Option<&'a str>,
    pub auto_accept: &'a AutoAcceptConfig,
    pub auto_reply: &'a SleepAutoReplyConfig,
}

/// What to do with a notification. For invite requests the order is:
/// 1. Auto-Accept, when it's on and the sender qualifies (list + player cap);
/// 2. the sleep auto-reply, when it's on for this phase and the sender is in
///    its audience;
/// 3. Auto-Accept's decline message, for requests it turned down;
/// 4. nothing (left for you).
///
/// Invites only get the sleep auto-reply.
pub fn decide(kind: NotifKind, sender: &str, ctx: &InviteCtx) -> InviteAction {
    let r = ctx.auto_reply;
    let sleep_reply = |wanted: bool, target: ReplyTarget, slot: u32, text: &str| {
        (wanted && r.active_in(ctx.phase) && r.includes(sender) && slot <= MAX_MESSAGE_SLOT)
            .then(|| InviteAction::SleepReply(reply_slot(target, slot, text)))
    };
    match kind {
        NotifKind::Invite => sleep_reply(r.reply_to_invites, ReplyTarget::InviteReply, r.invite_reply_slot, &r.invite_reply_text)
            .unwrap_or(InviteAction::Ignore),
        NotifKind::RequestInvite => {
            let aa = ctx.auto_accept;
            let aa_active = aa.enabled && (!aa.only_when_sleep || ctx.phase.is_active());
            let listed = aa.player_ids.iter().any(|id| id == sender);
            let listed_ok = match aa.list_mode {
                ListMode::Whitelist => listed,
                ListMode::Blacklist => !listed,
            };
            let under_limit = !aa.max_players_enabled || ctx.player_count < aa.max_players;
            let eligible = aa_active && listed_ok && under_limit;
            if eligible {
                match ctx.instance {
                    Some(instance) => {
                        return InviteAction::Accept {
                            instance: instance.to_string(),
                            message: (aa.invite_message_enabled && aa.invite_message_slot <= MAX_MESSAGE_SLOT).then(|| {
                                reply_slot(ReplyTarget::InviteMessage, aa.invite_message_slot, &aa.invite_message_text)
                            }),
                        }
                    }
                    // Can't accept yet; they still get the sleep reply if on, but
                    // not the decline message (they would have been let in).
                    None => log::warn!("auto-accept: no current instance known yet; skipping"),
                }
            }
            if let Some(a) = sleep_reply(r.reply_to_requests, ReplyTarget::RequestReply, r.request_reply_slot, &r.request_reply_text) {
                return a;
            }
            if aa_active && !eligible && aa.decline_message_enabled && aa.decline_message_slot <= MAX_MESSAGE_SLOT {
                return InviteAction::Decline(reply_slot(ReplyTarget::Decline, aa.decline_message_slot, &aa.decline_message_text));
            }
            InviteAction::Ignore
        }
    }
}

fn reply_slot(target: ReplyTarget, slot: u32, text: &str) -> ReplySlotConfig {
    ReplySlotConfig { target, slot, text: normalize_invite_message(text), in_use: true }
}

/// Notifications we've already acted on (bounded).
const HANDLED_CAP: usize = 512;
/// Don't send the same person the sleep auto-reply more often than this, even
/// for separate notifications (spamming "request invite" gets one reply).
pub const REPLY_COOLDOWN: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub struct Handled {
    order: VecDeque<String>,
    ids: HashSet<String>,
    replied: HashMap<String, Instant>,
}

impl Handled {
    pub fn seen(&self, notif_id: &str) -> bool {
        self.ids.contains(notif_id)
    }

    /// Record a notification as acted on.
    pub fn mark(&mut self, notif_id: &str) {
        if self.ids.insert(notif_id.to_string()) {
            self.order.push_back(notif_id.to_string());
            while self.order.len() > HANDLED_CAP {
                if let Some(old) = self.order.pop_front() {
                    self.ids.remove(&old);
                }
            }
        }
    }

    /// May `sender` get a sleep auto-reply now? Records it when yes.
    pub fn reply_allowed(&mut self, sender: &str, now: Instant) -> bool {
        self.replied.retain(|_, t| now.duration_since(*t) < REPLY_COOLDOWN);
        if self.replied.contains_key(sender) {
            return false;
        }
        self.replied.insert(sender.to_string(), now);
        true
    }
}

/// Once-only + per-sender pacing on top of `decide`: the action to carry out
/// for this notification (`Ignore` for repeats). Marks it handled.
pub fn admit(handled: &mut Handled, notif_id: &str, sender: &str, action: InviteAction, now: Instant) -> InviteAction {
    if action == InviteAction::Ignore || handled.seen(notif_id) {
        return InviteAction::Ignore;
    }
    if matches!(action, InviteAction::SleepReply(_)) && !handled.reply_allowed(sender, now) {
        log::info!("sleep auto-reply: already replied to {sender} recently; skipping");
        handled.mark(notif_id);
        return InviteAction::Ignore;
    }
    handled.mark(notif_id);
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use nemurixr_core::config::{PhaseStatus, ReplyAudience, StatusConfig};

    fn obs(status: &str, desc: &str) -> Observed {
        Observed { status: Some(status.into()), description: Some(desc.into()) }
    }

    fn sleepy() -> SleepStatusConfig {
        SleepStatusConfig {
            enabled: true,
            on_sleep: PhaseStatus { status: Some(VrcStatus::Busy), description: Some("Sleeping zzz".into()) },
            restore_on_wake: true,
            ..Default::default()
        }
    }

    /// Drives a controller like the background loop does, with the account's
    /// status following our successful pushes.
    struct Sim {
        c: StatusController,
        observed: Observed,
        now: Instant,
        pushes: Vec<StatusPush>,
    }

    impl Sim {
        fn new(observed: Observed) -> Self {
            Self { c: StatusController::default(), observed, now: Instant::now(), pushes: Vec::new() }
        }
        fn step(&mut self, phase: SleepPhase, cfg: &SleepStatusConfig, pc: Option<VrcStatus>, ok: bool) -> Option<StatusPush> {
            let inp = StatusInputs { phase, cfg, player_count: pc, observed: &self.observed, in_game: true };
            let p = self.c.tick(&inp, self.now)?;
            self.c.settle(ok, self.now);
            if ok {
                if let Some(s) = p.status {
                    self.observed.status = Some(s.api_str().into());
                }
                if let Some(d) = &p.description {
                    self.observed.description = Some(d.clone());
                }
                self.pushes.push(p.clone());
            }
            Some(p)
        }
        fn later(&mut self, d: Duration) {
            self.now += d;
        }
    }

    #[test]
    fn nothing_is_pushed_while_vrchat_is_not_running() {
        let cfg = sleepy();
        let observed = obs("join me", "Hi!");
        let mut c = StatusController::default();
        let now = Instant::now();
        let inp = |phase, in_game| StatusInputs { phase, cfg: &cfg, player_count: None, observed: &observed, in_game };
        assert_eq!(c.tick(&inp(SleepPhase::Awake, false), now), None);
        assert_eq!(c.tick(&inp(SleepPhase::Sleep, false), now), None, "asleep, but VRChat is closed");
        assert!(c.tick(&inp(SleepPhase::Sleep, true), now).is_some(), "pushed once VRChat runs");
    }

    #[test]
    fn pushes_the_phase_status_once_and_restores_on_wake() {
        let cfg = sleepy();
        let mut s = Sim::new(obs("join me", "Hi!"));
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true), None, "nothing at launch");
        assert_eq!(s.step(SleepPhase::Prepare, &cfg, None, true), None, "Prepare leaves it unchanged");
        let p = s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        assert_eq!(p, StatusPush { status: Some(VrcStatus::Busy), description: Some("Sleeping zzz".into()) });
        // Steady state: no repeats.
        for _ in 0..5 {
            assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, true), None);
        }
        let p = s.step(SleepPhase::Awake, &cfg, None, true).unwrap();
        assert_eq!(p, StatusPush { status: Some(VrcStatus::JoinMe), description: Some("Hi!".into()) });
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true), None, "restore is one-shot");
        assert_eq!(s.pushes.len(), 2);
    }

    #[test]
    fn no_restore_when_turned_off_or_when_you_changed_it_yourself() {
        let mut cfg = sleepy();
        cfg.restore_on_wake = false;
        let mut s = Sim::new(obs("join me", "Hi!"));
        s.step(SleepPhase::Awake, &cfg, None, true);
        s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true), None);

        // You set Ask Me yourself while asleep: we neither fight it nor undo it
        // on waking; the description you didn't touch is restored.
        let cfg = sleepy();
        let mut s = Sim::new(obs("join me", "Hi!"));
        s.step(SleepPhase::Awake, &cfg, None, true);
        s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        s.observed.status = Some("ask me".into());
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, true), None, "no fighting");
        let p = s.step(SleepPhase::Awake, &cfg, None, true).unwrap();
        assert_eq!(p, StatusPush { status: None, description: Some("Hi!".into()) });
    }

    #[test]
    fn awake_values_win_over_restore_and_apply_only_on_waking() {
        let mut cfg = sleepy();
        cfg.on_wake.status = Some(VrcStatus::Active);
        let mut s = Sim::new(obs("join me", "Hi!"));
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true), None, "not at launch");
        s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        let p = s.step(SleepPhase::Awake, &cfg, None, true).unwrap();
        assert_eq!(p, StatusPush { status: Some(VrcStatus::Active), description: Some("Hi!".into()) });
    }

    #[test]
    fn sleep_wins_over_the_player_count_automation_by_default() {
        let cfg = sleepy();
        let mut s = Sim::new(obs("active", ""));
        // Awake in a busy world: the player-count automation decides.
        assert_eq!(s.step(SleepPhase::Awake, &cfg, Some(VrcStatus::AskMe), true).unwrap().status, Some(VrcStatus::AskMe));
        assert_eq!(s.step(SleepPhase::Prepare, &cfg, Some(VrcStatus::AskMe), true), None);
        // Asleep: the sleep status wins, and the room filling up doesn't flip it.
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, Some(VrcStatus::AskMe), true).unwrap().status, Some(VrcStatus::Busy));
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, Some(VrcStatus::JoinMe), true), None);
        // Waking with the player-count automation active: it owns the status
        // (no restore to "active" first, then a second push).
        let p = s.step(SleepPhase::Awake, &cfg, Some(VrcStatus::JoinMe), true).unwrap();
        assert_eq!(p, StatusPush { status: Some(VrcStatus::JoinMe), description: Some(String::new()) });
        assert_eq!(s.step(SleepPhase::Awake, &cfg, Some(VrcStatus::JoinMe), true), None);
    }

    #[test]
    fn player_count_can_win_instead() {
        let mut cfg = sleepy();
        cfg.priority = StatusPriority::PlayerCountWins;
        let mut s = Sim::new(obs("active", ""));
        s.step(SleepPhase::Awake, &cfg, None, true);
        let p = s.step(SleepPhase::Sleep, &cfg, Some(VrcStatus::JoinMe), true).unwrap();
        assert_eq!(p, StatusPush { status: Some(VrcStatus::JoinMe), description: Some("Sleeping zzz".into()) });
        // Leaving the world: the player-count automation goes quiet, sleep fills in.
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, true).unwrap().status, Some(VrcStatus::Busy));
        // The status was the sleep automation's after all: restored on wake.
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true).unwrap(), StatusPush {
            status: Some(VrcStatus::Active),
            description: Some(String::new())
        });
    }

    #[test]
    fn only_pushes_what_differs_from_what_is_set() {
        let cfg = sleepy();
        let mut s = Sim::new(obs("busy", "Sleeping zzz"));
        s.step(SleepPhase::Awake, &cfg, None, true);
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, true), None, "already busy + same text");
        assert_eq!(s.step(SleepPhase::Awake, &cfg, None, true), None, "nothing changed, nothing to restore");
        let mut s = Sim::new(obs("busy", "Hi!"));
        s.step(SleepPhase::Awake, &cfg, None, true);
        let p = s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        assert_eq!(p, StatusPush { status: None, description: Some("Sleeping zzz".into()) });
    }

    #[test]
    fn descriptions_are_sanitized_before_sending() {
        let mut cfg = sleepy();
        cfg.on_sleep.description = Some(format!("  {}\n", "z".repeat(50)));
        let mut s = Sim::new(Observed::default());
        s.step(SleepPhase::Awake, &cfg, None, true);
        let p = s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        assert_eq!(p.description.unwrap(), "z".repeat(32));
    }

    #[test]
    fn failures_retry_spaced_out_then_give_up() {
        let cfg = sleepy();
        let mut s = Sim::new(obs("active", ""));
        s.step(SleepPhase::Awake, &cfg, None, true);
        assert!(s.step(SleepPhase::Sleep, &cfg, None, false).is_some());
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, false), None, "waits before retrying");
        s.later(RETRY_AFTER);
        assert!(s.step(SleepPhase::Sleep, &cfg, None, false).is_some(), "2nd attempt");
        s.later(RETRY_AFTER);
        assert!(s.step(SleepPhase::Sleep, &cfg, None, false).is_some(), "3rd attempt");
        s.later(RETRY_AFTER);
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, false), None, "gave up");
        // A new phase is a new wish.
        assert!(s.step(SleepPhase::Awake, &cfg, None, true).is_none(), "nothing was changed, nothing to restore");
    }

    #[test]
    fn disabled_feature_leaves_only_the_player_count_automation() {
        let mut cfg = sleepy();
        cfg.enabled = false;
        let mut s = Sim::new(obs("active", ""));
        s.step(SleepPhase::Awake, &cfg, None, true);
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, None, true), None);
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, Some(VrcStatus::AskMe), true).unwrap().status, Some(VrcStatus::AskMe));
        // It goes quiet, then becomes active again with the same wish: re-applied
        // (as the player-count automation always did) unless it's already set.
        s.step(SleepPhase::Sleep, &cfg, None, true);
        s.observed.status = Some("join me".into());
        assert_eq!(s.step(SleepPhase::Sleep, &cfg, Some(VrcStatus::AskMe), true).unwrap().status, Some(VrcStatus::AskMe));
    }

    #[test]
    fn signing_out_reapplies_after_sign_in() {
        let cfg = sleepy();
        let mut s = Sim::new(obs("active", ""));
        s.step(SleepPhase::Awake, &cfg, None, true);
        s.step(SleepPhase::Sleep, &cfg, None, true).unwrap();
        s.c.signed_out();
        s.observed = Observed::default();
        assert!(s.step(SleepPhase::Sleep, &cfg, None, true).is_some());
    }

    #[test]
    fn player_count_wish() {
        let sa = StatusConfig { enabled: true, player_limit: 3, only_when_sleep: true, ..Default::default() };
        assert_eq!(player_count_status(&sa, true, SleepPhase::Awake, 5), None, "only when sleeping");
        assert_eq!(player_count_status(&sa, true, SleepPhase::Sleep, 5), Some(sa.at_or_above_status));
        assert_eq!(player_count_status(&sa, true, SleepPhase::Sleep, 2), Some(sa.below_status));
        assert_eq!(player_count_status(&sa, false, SleepPhase::Sleep, 5), None, "not in a world");
    }

    // ---- invites ----

    fn aa_whitelist(ids: &[&str]) -> AutoAcceptConfig {
        AutoAcceptConfig { enabled: true, player_ids: ids.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    fn reply_on() -> SleepAutoReplyConfig {
        SleepAutoReplyConfig { enabled: true, invite_reply_slot: 2, request_reply_slot: 4, ..Default::default() }
    }

    fn sleep_reply(target: ReplyTarget, slot: u32, text: &str) -> InviteAction {
        InviteAction::SleepReply(reply_slot(target, slot, text))
    }

    fn decline(slot: u32, text: &str) -> InviteAction {
        InviteAction::Decline(reply_slot(ReplyTarget::Decline, slot, text))
    }

    fn ctx<'a>(phase: SleepPhase, aa: &'a AutoAcceptConfig, r: &'a SleepAutoReplyConfig) -> InviteCtx<'a> {
        InviteCtx { phase, player_count: 1, instance: Some("wrld_x:1"), auto_accept: aa, auto_reply: r }
    }

    #[test]
    fn requests_auto_accept_first_then_sleep_reply_then_decline() {
        let mut aa = aa_whitelist(&["usr_friend"]);
        aa.decline_message_enabled = true;
        aa.decline_message_slot = 9;
        let r = reply_on();
        let c = ctx(SleepPhase::Sleep, &aa, &r);
        assert_eq!(
            decide(NotifKind::RequestInvite, "usr_friend", &c),
            InviteAction::Accept { instance: "wrld_x:1".into(), message: None }
        );
        assert_eq!(decide(NotifKind::RequestInvite, "usr_other", &c), sleep_reply(ReplyTarget::RequestReply, 4, ""));
        // Awake: no sleep reply, so auto-accept's decline message applies.
        let c = ctx(SleepPhase::Awake, &aa, &r);
        assert_eq!(decide(NotifKind::RequestInvite, "usr_other", &c), decline(9, ""));
        // Auto-reply off for requests: decline message even while asleep.
        let mut r2 = reply_on();
        r2.reply_to_requests = false;
        let c = ctx(SleepPhase::Sleep, &aa, &r2);
        assert_eq!(decide(NotifKind::RequestInvite, "usr_other", &c), decline(9, ""));
    }

    #[test]
    fn a_whitelisted_friend_without_a_known_instance_gets_the_reply_not_the_decline() {
        let mut aa = aa_whitelist(&["usr_friend"]);
        aa.decline_message_enabled = true;
        let r = reply_on();
        let mut c = ctx(SleepPhase::Sleep, &aa, &r);
        c.instance = None;
        assert_eq!(decide(NotifKind::RequestInvite, "usr_friend", &c), sleep_reply(ReplyTarget::RequestReply, 4, ""));
        let off = SleepAutoReplyConfig::default();
        let mut c = ctx(SleepPhase::Sleep, &aa, &off);
        c.instance = None;
        assert_eq!(decide(NotifKind::RequestInvite, "usr_friend", &c), InviteAction::Ignore);
    }

    #[test]
    fn invites_only_get_the_sleep_reply_in_the_right_phase_and_audience() {
        let aa = aa_whitelist(&[]);
        let mut r = reply_on();
        assert_eq!(decide(NotifKind::Invite, "usr_a", &ctx(SleepPhase::Sleep, &aa, &r)), sleep_reply(ReplyTarget::InviteReply, 2, ""));
        assert_eq!(decide(NotifKind::Invite, "usr_a", &ctx(SleepPhase::Prepare, &aa, &r)), InviteAction::Ignore);
        assert_eq!(decide(NotifKind::Invite, "usr_a", &ctx(SleepPhase::Awake, &aa, &r)), InviteAction::Ignore);
        r.also_when_preparing = true;
        assert_eq!(decide(NotifKind::Invite, "usr_a", &ctx(SleepPhase::Prepare, &aa, &r)), sleep_reply(ReplyTarget::InviteReply, 2, ""));
        r.audience = ReplyAudience::Blacklist;
        r.player_ids = vec!["usr_a".into()];
        assert_eq!(decide(NotifKind::Invite, "usr_a", &ctx(SleepPhase::Sleep, &aa, &r)), InviteAction::Ignore);
        assert_eq!(decide(NotifKind::Invite, "usr_b", &ctx(SleepPhase::Sleep, &aa, &r)), sleep_reply(ReplyTarget::InviteReply, 2, ""));
        r.reply_to_invites = false;
        assert_eq!(decide(NotifKind::Invite, "usr_b", &ctx(SleepPhase::Sleep, &aa, &r)), InviteAction::Ignore);
        // A slot VRChat doesn't have is never sent.
        let mut bad = reply_on();
        bad.invite_reply_slot = 12;
        assert_eq!(decide(NotifKind::Invite, "usr_b", &ctx(SleepPhase::Sleep, &aa, &bad)), InviteAction::Ignore);
        // Auto-accept never handles invites (only invite requests).
        let off = SleepAutoReplyConfig::default();
        assert_eq!(decide(NotifKind::Invite, "usr_b", &ctx(SleepPhase::Sleep, &aa_whitelist(&["usr_b"]), &off)), InviteAction::Ignore);
        assert_eq!(NotifKind::from_type("friendRequest"), None);
    }

    #[test]
    fn replies_carry_their_normalized_text() {
        let mut aa = aa_whitelist(&[]);
        aa.decline_message_enabled = true;
        aa.decline_message_slot = 9;
        aa.decline_message_text = "  Not   now ".into();
        let mut r = reply_on();
        r.invite_reply_text = "Sleeping\nzzz".into();
        r.request_reply_text = "Asleep, sorry".into();
        let c = ctx(SleepPhase::Sleep, &aa, &r);
        assert_eq!(decide(NotifKind::Invite, "usr_a", &c), sleep_reply(ReplyTarget::InviteReply, 2, "Sleeping zzz"));
        assert_eq!(decide(NotifKind::RequestInvite, "usr_a", &c), sleep_reply(ReplyTarget::RequestReply, 4, "Asleep, sorry"));
        let c = ctx(SleepPhase::Awake, &aa, &r);
        assert_eq!(decide(NotifKind::RequestInvite, "usr_a", &c), decline(9, "Not now"));
        // The invite message on accept carries its text too.
        let mut aa2 = aa_whitelist(&["usr_friend"]);
        aa2.invite_message_enabled = true;
        aa2.invite_message_slot = 1;
        aa2.invite_message_text = " Come in,  I'm asleep ".into();
        assert_eq!(
            decide(NotifKind::RequestInvite, "usr_friend", &ctx(SleepPhase::Sleep, &aa2, &r)),
            InviteAction::Accept {
                instance: "wrld_x:1".into(),
                message: Some(reply_slot(ReplyTarget::InviteMessage, 1, "Come in, I'm asleep"))
            }
        );
        // A decline slot VRChat doesn't have is never sent.
        aa.decline_message_slot = 12;
        assert_eq!(decide(NotifKind::RequestInvite, "usr_a", &ctx(SleepPhase::Awake, &aa, &r)), InviteAction::Ignore);
    }

    #[test]
    fn each_notification_is_answered_once_and_senders_are_paced() {
        let mut h = Handled::default();
        let now = Instant::now();
        let reply = sleep_reply(ReplyTarget::InviteReply, 0, "");
        assert_eq!(admit(&mut h, "not_1", "usr_a", reply.clone(), now), reply);
        assert_eq!(admit(&mut h, "not_1", "usr_a", reply.clone(), now), InviteAction::Ignore, "same notification");
        assert_eq!(admit(&mut h, "not_2", "usr_a", reply.clone(), now), InviteAction::Ignore, "same sender, too soon");
        assert_eq!(admit(&mut h, "not_3", "usr_b", reply.clone(), now), reply);
        assert_eq!(admit(&mut h, "not_4", "usr_a", reply.clone(), now + REPLY_COOLDOWN), reply, "cooldown over");
        // Accepts aren't paced per sender, but are still once per notification.
        let accept = InviteAction::Accept { instance: "wrld_x:1".into(), message: None };
        assert_eq!(admit(&mut h, "not_5", "usr_a", accept.clone(), now), accept);
        assert_eq!(admit(&mut h, "not_5", "usr_a", accept.clone(), now), InviteAction::Ignore);
        // An ignored notification isn't recorded (nothing was done).
        assert_eq!(admit(&mut h, "not_6", "usr_c", InviteAction::Ignore, now), InviteAction::Ignore);
        assert!(!h.seen("not_6"));
    }

    #[test]
    fn handled_set_is_bounded() {
        let mut h = Handled::default();
        for i in 0..(HANDLED_CAP + 10) {
            h.mark(&format!("not_{i}"));
        }
        assert!(!h.seen("not_0"));
        assert!(h.seen(&format!("not_{}", HANDLED_CAP + 9)));
        assert_eq!(h.ids.len(), HANDLED_CAP);
    }
}
