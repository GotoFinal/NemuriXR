// Making sure an automatic reply says what you configured, modelled on
// OyasumiVR's `ensureInviteMessage`.
//
// A VRChat reply (`POST /invite/{id}/response`) only names a message slot; the
// text is whatever that slot says on VRChat right now, and you (or anything
// else) can change it at any time. So each reply type stores the wanted text
// next to its preferred slot, and before replying the slot is resolved:
//
//   (a) the preferred slot says the text            → use it;
//   (b) another slot of that type says it            → use that one;
//   (c) the preferred slot can be edited now         → write the text, use it;
//   (d) another slot can be edited now               → write the text into the
//       highest-numbered one (as OyasumiVR does), use it;
//   (e) nothing can be edited yet                     → no slot.
//
// With no slot (e), or when the list can't be loaded, the write fails or
// VRChat saves different text, the reply still goes out but WITHOUT a message
// (like OyasumiVR: the slot field is left out), so it never carries text you
// didn't choose and nothing is left unanswered.
//
// Slots another reply of the same type relies on are never written in (d) —
// the Sleep Auto-Reply to invite requests and Auto-Accept's decline message
// share the `requestResponse` slots — and a slot holding another reply's text
// is never overwritten. The same goes for Auto-Accept's invite message
// (`message` slots), which nothing else uses today.
//
// The decisions are pure (`resolve`); `ensure` drives them against a
// `Messages` backend (the VRChat API, or a fake in the tests) with the list
// cache in `SlotCache`.
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nemurixr_core::config::{normalize_invite_message, ReplySlotConfig, ReplyTarget, VrchatConfig};
use serde::Serialize;

use crate::vrchat_api::InviteMessage;

/// A loaded message list is trusted this long before it's loaded again.
pub const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// "Check now" reloads at most this often per message type.
pub const CHECK_MIN_INTERVAL: Duration = Duration::from_secs(15);
/// After we edit a slot, we don't edit it again for this long, whatever the
/// list says (VRChat allows about one edit per slot per hour).
pub const SLOT_EDIT_COOLDOWN: Duration = Duration::from_secs(60 * 60);

/// One message slot as last seen from VRChat.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub slot: u32,
    pub message: String,
    /// When the slot can be edited again: from `remainingCooldownMinutes`
    /// counted from when the list was loaded (at or before that = now).
    /// `None` = VRChat says `canBeUpdated: false` without a cooldown.
    pub editable_at: Option<Instant>,
}

impl Slot {
    pub fn from_api(m: &InviteMessage, fetched: Instant) -> Self {
        let editable_at = if m.cooldown_minutes > 0 {
            Some(fetched + Duration::from_secs(u64::from(m.cooldown_minutes) * 60))
        } else if m.can_update {
            Some(fetched)
        } else {
            None
        };
        Slot { slot: m.slot, message: m.message.clone(), editable_at }
    }

    pub fn editable(&self, now: Instant) -> bool {
        self.editable_at.is_some_and(|t| now >= t)
    }

    /// Does the slot say `text` (already normalized)? Compared normalized, so
    /// whitespace differences don't count.
    pub fn says(&self, text: &str) -> bool {
        normalize_invite_message(&self.message) == text
    }

    /// Back to the API shape for the UI, the cooldown counted from `now`.
    pub fn to_api(&self, now: Instant) -> InviteMessage {
        let (can_update, cooldown_minutes) = match self.editable_at {
            Some(t) if now >= t => (true, 0),
            Some(t) => (false, minutes_until(t, now)),
            None => (false, 0),
        };
        InviteMessage { slot: self.slot, message: self.message.clone(), can_update, cooldown_minutes }
    }
}

fn minutes_until(t: Instant, now: Instant) -> u32 {
    let secs = t.saturating_duration_since(now).as_secs();
    secs.div_ceil(60).min(u64::from(u32::MAX)) as u32
}

/// What the other replies of the same message type rely on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Others {
    /// Their preferred slots (never picked as "another slot" to write into).
    pub slots: Vec<u32>,
    /// Their texts (a slot saying one of them is never overwritten).
    pub texts: Vec<String>,
}

impl Others {
    /// The other replies switched on that share `target`'s message type.
    pub fn of(cfg: &VrchatConfig, target: ReplyTarget) -> Self {
        let mut o = Others::default();
        for t in ReplyTarget::ALL {
            if t == target || t.message_kind() != target.message_kind() {
                continue;
            }
            let r = cfg.reply_slot(t);
            if r.in_use {
                o.slots.push(r.slot);
                if !r.text.is_empty() {
                    o.texts.push(r.text);
                }
            }
        }
        o
    }

    fn hold(&self, s: &Slot, mine: &str) -> bool {
        self.texts.iter().any(|t| t != mine && s.says(t))
    }
}

/// How a reply's slot is resolved (see the top of this file).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    /// No text configured (configs from before it existed): the slot is sent
    /// as it is, unchecked.
    Unchecked { slot: u32 },
    /// (a)
    UsePreferred { slot: u32 },
    /// (b)
    UseMatching { slot: u32 },
    /// (c)
    RepairPreferred { slot: u32 },
    /// (d)
    WriteOther { slot: u32 },
    /// (e) — `editable_at`: when the first slot we may write frees up, if known.
    Blocked { editable_at: Option<Instant> },
}

/// Resolve the slot for `text` (normalized; empty = unchecked) with
/// `preferred` as the preferred slot, against the type's slots as last seen.
pub fn resolve(slots: &[Slot], preferred: u32, text: &str, others: &Others, now: Instant) -> Plan {
    if text.is_empty() {
        return Plan::Unchecked { slot: preferred };
    }
    let pref = slots.iter().find(|s| s.slot == preferred);
    if pref.is_some_and(|s| s.says(text)) {
        return Plan::UsePreferred { slot: preferred };
    }
    if let Some(s) = slots.iter().filter(|s| s.says(text)).min_by_key(|s| s.slot) {
        return Plan::UseMatching { slot: s.slot };
    }
    let pref_writable = |s: &Slot| s.slot == preferred && !others.hold(s, text);
    if let Some(s) = pref.filter(|s| pref_writable(s) && s.editable(now)) {
        return Plan::RepairPreferred { slot: s.slot };
    }
    let other_writable = |s: &Slot| s.slot != preferred && !others.slots.contains(&s.slot) && !others.hold(s, text);
    if let Some(s) = slots.iter().filter(|s| other_writable(s) && s.editable(now)).max_by_key(|s| s.slot) {
        return Plan::WriteOther { slot: s.slot };
    }
    let editable_at = slots.iter().filter(|s| pref_writable(s) || other_writable(s)).filter_map(|s| s.editable_at).min();
    Plan::Blocked { editable_at }
}

/// A loaded message list.
#[derive(Clone, Debug)]
pub struct List {
    pub fetched_at: Instant,
    /// Invalidated (we or you edited a slot since): reloaded before it's used.
    pub stale: bool,
    pub slots: Vec<Slot>,
}

/// Message lists per type, as last loaded, plus what we need to never edit
/// a slot more often than VRChat allows.
#[derive(Default)]
pub struct SlotCache {
    lists: HashMap<&'static str, List>,
    /// Our own edits: (user, type, slot) → when. Kept across sign-out: the
    /// cooldown is VRChat's, per account.
    edits: HashMap<(String, &'static str, u32), Instant>,
    /// Texts VRChat saved differently from how we wrote them: (type, text) →
    /// what it saved. Not written again until "Check now" or sign-out, so a
    /// rewrite can't make us burn through every slot.
    rewritten: HashMap<(&'static str, String), String>,
}

impl SlotCache {
    /// The list for `kind` if it can be used without reloading.
    pub fn fresh(&self, kind: &'static str, now: Instant) -> Option<&List> {
        self.lists.get(kind).filter(|l| !l.stale && now.saturating_duration_since(l.fetched_at) < CACHE_TTL)
    }

    /// The list for `kind` as last seen, however old (for the UI).
    pub fn last_seen(&self, kind: &'static str) -> Option<&List> {
        self.lists.get(kind)
    }

    /// Does `kind` need loading? A "Check now" (`force`) reloads unless the
    /// list was loaded in the last `CHECK_MIN_INTERVAL`.
    pub fn needs_load(&self, kind: &'static str, force: bool, now: Instant) -> bool {
        match self.lists.get(kind) {
            None => true,
            Some(l) if l.stale => true,
            Some(l) => now.saturating_duration_since(l.fetched_at) >= if force { CHECK_MIN_INTERVAL } else { CACHE_TTL },
        }
    }

    pub fn store(&mut self, kind: &'static str, msgs: &[InviteMessage], now: Instant) {
        let mut slots: Vec<Slot> = msgs.iter().map(|m| Slot::from_api(m, now)).collect();
        slots.sort_by_key(|s| s.slot);
        self.lists.insert(kind, List { fetched_at: now, stale: false, slots });
    }

    /// A slot of `kind` was edited: reload before the next use.
    pub fn invalidate(&mut self, kind: &'static str) {
        if let Some(l) = self.lists.get_mut(kind) {
            l.stale = true;
        }
    }

    /// Signed out: forget the lists and rewrites (not our edit times).
    pub fn clear(&mut self) {
        self.lists.clear();
        self.rewritten.clear();
    }

    /// "Check now" reloaded `kind`: give rewritten texts another try.
    pub fn forget_rewrites(&mut self, kind: &'static str) {
        self.rewritten.retain(|(k, _), _| *k != kind);
    }

    pub fn note_edit(&mut self, user: &str, kind: &'static str, slot: u32, now: Instant) {
        self.edits.retain(|_, t| now.saturating_duration_since(*t) < SLOT_EDIT_COOLDOWN);
        self.edits.insert((user.to_string(), kind, slot), now);
    }

    /// `kind`'s slots as last seen, with our own recent edits folded into
    /// their cooldowns. Empty if never loaded.
    pub fn slots(&self, user: &str, kind: &'static str) -> Vec<Slot> {
        let Some(l) = self.lists.get(kind) else { return Vec::new() };
        l.slots
            .iter()
            .map(|s| {
                let mut s = s.clone();
                if let Some(edited) = self.edits.get(&(user.to_string(), kind, s.slot)) {
                    s.editable_at = s.editable_at.map(|t| t.max(*edited + SLOT_EDIT_COOLDOWN));
                }
                s
            })
            .collect()
    }
}

/// A failed slot edit.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteError {
    pub message: String,
    /// VRChat refused it because of the edit cooldown (429).
    pub cooldown: bool,
}

/// Where the message lists come from (the VRChat API; a fake in tests).
pub trait Messages {
    fn user(&self) -> Option<String>;
    /// `GET /message/{userId}/{kind}`.
    fn list(&mut self, kind: &'static str) -> Result<Vec<InviteMessage>, String>;
    /// `PUT /message/{userId}/{kind}/{slot}`; VRChat answers with the list.
    fn write(&mut self, kind: &'static str, slot: u32, text: &str) -> Result<Vec<InviteMessage>, WriteError>;
}

/// The slot to reply with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    pub slot: u32,
    pub plan: Plan,
}

/// Why a reply has no slot it can be sent with (it goes out without a message).
#[derive(Clone, Debug, PartialEq)]
pub enum NoSlot {
    NotSignedIn,
    LoadFailed(String),
    /// (e): no slot says the text and none can be edited yet.
    Blocked { editable_at: Option<Instant> },
    WriteFailed { slot: u32, error: String },
    /// VRChat saved `slot` with different text than we wrote.
    Rewritten { slot: u32, stored: String },
}

impl NoSlot {
    /// Why, in words, for the log and the UI (slots numbered from 1, like the
    /// UI shows them).
    pub fn describe(&self, want: &ReplySlotConfig) -> String {
        let text = &want.text;
        match self {
            NoSlot::NotSignedIn => "not signed in to VRChat".into(),
            NoSlot::LoadFailed(e) => format!("couldn't load your messages from VRChat to check the text ({e})"),
            NoSlot::Blocked { .. } => format!(
                "slot {} no longer says “{text}”, no other slot does, and VRChat doesn't allow editing a free slot yet",
                want.slot + 1
            ),
            NoSlot::WriteFailed { slot, error } => format!("couldn't write “{text}” into slot {} ({error})", slot + 1),
            NoSlot::Rewritten { slot, stored } => {
                format!("VRChat saved slot {} as “{stored}” instead of “{text}”; change the text", slot + 1)
            }
        }
    }

    pub fn editable_at(&self) -> Option<Instant> {
        match self {
            NoSlot::Blocked { editable_at } => *editable_at,
            _ => None,
        }
    }
}

/// Make sure `want`'s reply goes out with its text: resolve the slot (loading
/// the list if the cache can't be used) and write the text where needed. One
/// edit at most per call. `Err` = no slot: reply without a message.
pub fn ensure<M: Messages>(
    m: &mut M,
    cache: &mut SlotCache,
    want: &ReplySlotConfig,
    others: &Others,
    now: Instant,
) -> Result<Ready, NoSlot> {
    if want.text.is_empty() {
        return Ok(Ready { slot: want.slot, plan: Plan::Unchecked { slot: want.slot } });
    }
    let Some(user) = m.user() else { return Err(NoSlot::NotSignedIn) };
    let kind = want.target.message_kind();
    if cache.fresh(kind, now).is_none() {
        let list = m.list(kind).map_err(NoSlot::LoadFailed)?;
        cache.store(kind, &list, now);
    }
    let plan = resolve(&cache.slots(&user, kind), want.slot, &want.text, others, now);
    let slot = match plan {
        Plan::Unchecked { slot } | Plan::UsePreferred { slot } | Plan::UseMatching { slot } => {
            return Ok(Ready { slot, plan });
        }
        Plan::Blocked { editable_at } => return Err(NoSlot::Blocked { editable_at }),
        Plan::RepairPreferred { slot } | Plan::WriteOther { slot } => slot,
    };
    if let Some(stored) = cache.rewritten.get(&(kind, want.text.clone())) {
        return Err(NoSlot::Rewritten { slot, stored: stored.clone() });
    }
    let written = m.write(kind, slot, &want.text);
    cache.invalidate(kind);
    let list = match written {
        Ok(list) => {
            cache.note_edit(&user, kind, slot, now);
            list
        }
        Err(e) => {
            if e.cooldown {
                cache.note_edit(&user, kind, slot, now);
            }
            return Err(NoSlot::WriteFailed { slot, error: e.message });
        }
    };
    let stored = match list.iter().find(|x| x.slot == slot) {
        Some(x) => x.message.clone(),
        None => {
            // The answer didn't include the slot: look it up.
            let list = m.list(kind).map_err(NoSlot::LoadFailed)?;
            cache.store(kind, &list, now);
            list.iter().find(|x| x.slot == slot).map(|x| x.message.clone()).unwrap_or_default()
        }
    };
    if normalize_invite_message(&stored) == want.text {
        Ok(Ready { slot, plan })
    } else {
        cache.rewritten.insert((kind, want.text.clone()), stored.clone());
        Err(NoSlot::Rewritten { slot, stored })
    }
}

// ---- for the UI ------------------------------------------------------------

/// A plan as the UI gets it (times as Unix seconds).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlanView {
    Unchecked { slot: u32 },
    UsePreferred { slot: u32 },
    UseMatching { slot: u32 },
    RepairPreferred { slot: u32 },
    WriteOther { slot: u32 },
    Blocked { editable_at: Option<u64> },
    /// The list was never loaded.
    Unknown,
}

/// What the UI shows for one reply: the text, the preferred slot, what that
/// slot says as last seen, and what the next reply will do.
#[derive(Clone, Debug, Serialize)]
pub struct ReplyCheck {
    pub target: ReplyTarget,
    /// The wanted text, normalized ("" = not set).
    pub text: String,
    pub slot: u32,
    /// The type's slots as last seen, cooldowns counted from now.
    pub messages: Vec<InviteMessage>,
    /// Seconds since the list was loaded from VRChat.
    pub checked_secs_ago: Option<u64>,
    /// What the preferred slot says, as last seen.
    pub slot_text: Option<String>,
    /// The preferred slot says the text (`None`: no text set / not seen).
    pub matches: Option<bool>,
    pub plan: PlanView,
    /// Loading the list failed (what's shown is older, if anything).
    pub error: Option<String>,
}

impl ReplyCheck {
    /// Replies of this type would go out with their message.
    pub fn has_slot(&self) -> bool {
        !matches!(self.plan, PlanView::Blocked { .. } | PlanView::Unknown)
    }
}

pub fn check_view(
    want: &ReplySlotConfig,
    others: &Others,
    slots: &[Slot],
    fetched_at: Option<Instant>,
    error: Option<String>,
    now: Instant,
) -> ReplyCheck {
    let pref = slots.iter().find(|s| s.slot == want.slot);
    let plan = match fetched_at {
        None if !want.text.is_empty() => PlanView::Unknown,
        _ => match resolve(slots, want.slot, &want.text, others, now) {
            Plan::Unchecked { slot } => PlanView::Unchecked { slot },
            Plan::UsePreferred { slot } => PlanView::UsePreferred { slot },
            Plan::UseMatching { slot } => PlanView::UseMatching { slot },
            Plan::RepairPreferred { slot } => PlanView::RepairPreferred { slot },
            Plan::WriteOther { slot } => PlanView::WriteOther { slot },
            Plan::Blocked { editable_at } => PlanView::Blocked { editable_at: editable_at.map(|t| unix_at(t, now)) },
        },
    };
    ReplyCheck {
        target: want.target,
        text: want.text.clone(),
        slot: want.slot,
        messages: slots.iter().map(|s| s.to_api(now)).collect(),
        checked_secs_ago: fetched_at.map(|t| now.saturating_duration_since(t).as_secs()),
        slot_text: pref.map(|s| s.message.clone()),
        matches: pref.filter(|_| !want.text.is_empty()).map(|s| s.says(&want.text)),
        plan,
        error,
    }
}

/// `t` (relative to `now`) as Unix seconds.
pub fn unix_at(t: Instant, now: Instant) -> u64 {
    let sys = SystemTime::now();
    let at = if t >= now { sys + (t - now) } else { sys - (now - t) };
    at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const MIN: Duration = Duration::from_secs(60);

    fn msg(slot: u32, text: &str, cooldown: u32) -> InviteMessage {
        InviteMessage { slot, message: text.into(), can_update: cooldown == 0, cooldown_minutes: cooldown }
    }

    /// 12 slots "Slot n", all editable, with some overrides.
    fn list(over: &[(u32, &str, u32)]) -> Vec<InviteMessage> {
        (0..12)
            .map(|i| match over.iter().find(|o| o.0 == i) {
                Some(&(s, t, c)) => msg(s, t, c),
                None => msg(i, &format!("Slot {i}"), 0),
            })
            .collect()
    }

    fn slots(over: &[(u32, &str, u32)], now: Instant) -> Vec<Slot> {
        list(over).iter().map(|m| Slot::from_api(m, now)).collect()
    }

    /// Every slot on cooldown for `minutes`, except the overrides.
    fn all_cooling(minutes: u32, over: &[(u32, &str, u32)]) -> Vec<InviteMessage> {
        (0..12)
            .map(|i| match over.iter().find(|o| o.0 == i) {
                Some(&(s, t, c)) => msg(s, t, c),
                None => msg(i, &format!("Slot {i}"), minutes),
            })
            .collect()
    }

    fn want(target: ReplyTarget, slot: u32, text: &str) -> ReplySlotConfig {
        ReplySlotConfig { target, slot, text: normalize_invite_message(text), in_use: true }
    }

    const NONE: Others = Others { slots: Vec::new(), texts: Vec::new() };

    // ---- resolve: branches a–e ----

    #[test]
    fn a_preferred_slot_already_says_it() {
        let now = Instant::now();
        let s = slots(&[(3, "Sleeping zzz", 30)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::UsePreferred { slot: 3 });
        // Whitespace differences don't count.
        let s = slots(&[(3, "  Sleeping   zzz ", 0)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::UsePreferred { slot: 3 });
    }

    #[test]
    fn b_another_slot_says_it() {
        let now = Instant::now();
        let s = slots(&[(3, "edited", 0), (7, "Sleeping zzz", 50), (9, "Sleeping zzz", 0)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::UseMatching { slot: 7 }, "lowest matching slot, no edit");
    }

    #[test]
    fn c_preferred_slot_is_repaired_when_editable() {
        let now = Instant::now();
        let s = slots(&[(3, "edited", 0)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::RepairPreferred { slot: 3 });
    }

    #[test]
    fn d_otherwise_the_highest_editable_slot_is_written() {
        let now = Instant::now();
        let s = slots(&[(3, "edited", 20)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::WriteOther { slot: 11 });
        let s: Vec<Slot> = all_cooling(40, &[(3, "edited", 20), (5, "Slot 5", 0), (8, "Slot 8", 0)])
            .iter()
            .map(|m| Slot::from_api(m, now))
            .collect();
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::WriteOther { slot: 8 });
    }

    #[test]
    fn e_nothing_editable_means_blocked_until_the_first_slot_frees_up() {
        let now = Instant::now();
        let s: Vec<Slot> = all_cooling(40, &[(3, "edited", 25), (6, "Slot 6", 12)]).iter().map(|m| Slot::from_api(m, now)).collect();
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now), Plan::Blocked { editable_at: Some(now + 12 * MIN) });
        // …and once that time has passed, slot 6 is written.
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &NONE, now + 12 * MIN), Plan::WriteOther { slot: 6 });
        // An empty list (VRChat returned nothing): blocked, time unknown.
        assert_eq!(resolve(&[], 3, "Sleeping zzz", &NONE, now), Plan::Blocked { editable_at: None });
    }

    #[test]
    fn no_text_means_the_slot_is_sent_unchecked() {
        let now = Instant::now();
        let s = slots(&[(3, "whatever", 0)], now);
        assert_eq!(resolve(&s, 3, "", &NONE, now), Plan::Unchecked { slot: 3 });
    }

    // ---- cooldown fields ----

    #[test]
    fn cooldowns_are_read_from_remaining_minutes_and_can_be_updated() {
        let now = Instant::now();
        let s = Slot::from_api(&msg(0, "a", 0), now);
        assert!(s.editable(now));
        let s = Slot::from_api(&msg(0, "a", 30), now);
        assert!(!s.editable(now) && !s.editable(now + 29 * MIN) && s.editable(now + 30 * MIN));
        assert_eq!(s.to_api(now + 10 * MIN).cooldown_minutes, 20);
        assert!(s.to_api(now + 31 * MIN).can_update);
        // canBeUpdated false without remaining minutes: not editable, time unknown.
        let s = Slot::from_api(&InviteMessage { slot: 0, message: "a".into(), can_update: false, cooldown_minutes: 0 }, now);
        assert_eq!(s.editable_at, None);
        assert!(!s.editable(now + 120 * MIN));
        let s = vec![s];
        assert_eq!(resolve(&s, 0, "b", &NONE, now), Plan::Blocked { editable_at: None });
    }

    #[test]
    fn our_own_edits_count_as_a_cooldown_even_if_the_list_says_otherwise() {
        let now = Instant::now();
        let mut c = SlotCache::default();
        c.store("response", &list(&[]), now);
        c.note_edit("usr_me", "response", 11, now);
        let s = c.slots("usr_me", "response");
        assert!(!s[11].editable(now + 59 * MIN) && s[11].editable(now + SLOT_EDIT_COOLDOWN));
        assert!(c.slots("usr_other", "response")[11].editable(now), "per account");
        assert!(c.slots("usr_me", "requestResponse").is_empty(), "per type");
    }

    // ---- other replies of the same type ----

    #[test]
    fn slots_other_replies_rely_on_are_left_alone() {
        let now = Instant::now();
        // The decline message prefers slot 11 and says "Not now" (in slot 10).
        let others = Others { slots: vec![11], texts: vec!["Not now".into()] };
        let s = slots(&[(3, "edited", 20), (10, "Not now", 0)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &others, now), Plan::WriteOther { slot: 9 });
        // Its text in our preferred slot isn't overwritten either.
        let s = slots(&[(3, "Not now", 0)], now);
        assert_eq!(resolve(&s, 3, "Sleeping zzz", &others, now), Plan::WriteOther { slot: 10 });
        // Sharing the same text is fine.
        let s = slots(&[(3, "Not now", 0)], now);
        assert_eq!(resolve(&s, 3, "Not now", &others, now), Plan::UsePreferred { slot: 3 });
    }

    #[test]
    fn the_invite_message_has_its_own_message_type() {
        let mut cfg = VrchatConfig::default();
        cfg.auto_accept.enabled = true;
        cfg.auto_accept.invite_message_enabled = true;
        cfg.auto_accept.decline_message_enabled = true;
        cfg.auto_accept.decline_message_text = "Not now".into();
        cfg.sleep_auto_reply.enabled = true;
        assert_eq!(Others::of(&cfg, ReplyTarget::InviteMessage), Others::default(), "nothing else uses `message`");
        assert!(!Others::of(&cfg, ReplyTarget::Decline).slots.is_empty());
        // And it's resolved like the replies, in the `message` list.
        let now = Instant::now();
        let mut f = Fake::with("message", list(&[(1, "Come in!", 30)]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteMessage, 1, "Come in, I'm asleep");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now).unwrap().plan, Plan::WriteOther { slot: 11 });
        assert_eq!(f.writes, vec![("message", 11, "Come in, I'm asleep".to_string())]);
    }

    #[test]
    fn others_are_the_replies_switched_on_with_the_same_message_type() {
        let mut cfg = VrchatConfig::default();
        cfg.sleep_auto_reply.enabled = true;
        cfg.sleep_auto_reply.invite_reply_slot = 1;
        cfg.sleep_auto_reply.invite_reply_text = "Invite zzz".into();
        cfg.sleep_auto_reply.request_reply_slot = 4;
        cfg.sleep_auto_reply.request_reply_text = "Request  zzz".into();
        cfg.auto_accept.decline_message_slot = 9;
        cfg.auto_accept.decline_message_text = "Not now".into();
        assert_eq!(Others::of(&cfg, ReplyTarget::Decline), Others { slots: vec![4], texts: vec!["Request zzz".into()] });
        assert_eq!(Others::of(&cfg, ReplyTarget::RequestReply), Others::default(), "decline is off");
        assert_eq!(Others::of(&cfg, ReplyTarget::InviteReply), Others::default(), "nothing else uses `response`");
        cfg.auto_accept.enabled = true;
        cfg.auto_accept.decline_message_enabled = true;
        assert_eq!(Others::of(&cfg, ReplyTarget::RequestReply), Others { slots: vec![9], texts: vec!["Not now".into()] });
        // An unchecked reply (no text) still keeps its slot.
        cfg.auto_accept.decline_message_text.clear();
        assert_eq!(Others::of(&cfg, ReplyTarget::RequestReply), Others { slots: vec![9], texts: vec![] });
    }

    // ---- ensure, against a fake VRChat ----

    #[derive(Default)]
    struct Fake {
        user: Option<String>,
        lists: HashMap<&'static str, Vec<InviteMessage>>,
        loads: usize,
        writes: Vec<(&'static str, u32, String)>,
        /// Scripted write failures, in order.
        write_errors: VecDeque<WriteError>,
        /// VRChat stores this instead of what we write.
        rewrite_to: Option<String>,
        /// The write answer leaves out the slot.
        answer_without_slot: bool,
        fail_loads: bool,
    }

    impl Fake {
        fn with(kind: &'static str, l: Vec<InviteMessage>) -> Self {
            let mut f = Fake { user: Some("usr_me".into()), ..Default::default() };
            f.lists.insert(kind, l);
            f
        }
    }

    impl Messages for Fake {
        fn user(&self) -> Option<String> {
            self.user.clone()
        }
        fn list(&mut self, kind: &'static str) -> Result<Vec<InviteMessage>, String> {
            self.loads += 1;
            if self.fail_loads {
                return Err("VRChat returned 500".into());
            }
            Ok(self.lists.get(kind).cloned().unwrap_or_default())
        }
        fn write(&mut self, kind: &'static str, slot: u32, text: &str) -> Result<Vec<InviteMessage>, WriteError> {
            if let Some(e) = self.write_errors.pop_front() {
                return Err(e);
            }
            self.writes.push((kind, slot, text.to_string()));
            let stored = self.rewrite_to.clone().unwrap_or_else(|| text.to_string());
            let l = self.lists.entry(kind).or_default();
            if let Some(m) = l.iter_mut().find(|m| m.slot == slot) {
                m.message = stored;
                m.can_update = false;
                m.cooldown_minutes = 60;
            }
            let mut answer = l.clone();
            if self.answer_without_slot {
                answer.retain(|m| m.slot != slot);
            }
            Ok(answer)
        }
    }

    #[test]
    fn matching_slot_replies_without_editing_and_uses_the_cache() {
        let now = Instant::now();
        let mut f = Fake::with("response", list(&[(2, "Sleeping zzz", 0)]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 2, "Sleeping zzz");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now), Ok(Ready { slot: 2, plan: Plan::UsePreferred { slot: 2 } }));
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now + 4 * MIN), Ok(Ready { slot: 2, plan: Plan::UsePreferred { slot: 2 } }));
        assert_eq!(f.loads, 1, "cached for 5 minutes");
        assert!(f.writes.is_empty());
        ensure(&mut f, &mut c, &w, &NONE, now + CACHE_TTL).unwrap();
        assert_eq!(f.loads, 2, "reloaded after the TTL");
    }

    #[test]
    fn a_changed_slot_is_repaired_then_used_and_the_cache_reloaded() {
        let now = Instant::now();
        let mut f = Fake::with("requestResponse", list(&[(4, "Come in!", 0)]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::RequestReply, 4, "Asleep, sorry");
        let r = ensure(&mut f, &mut c, &w, &NONE, now).unwrap();
        assert_eq!(r, Ready { slot: 4, plan: Plan::RepairPreferred { slot: 4 } });
        assert_eq!(f.writes, vec![("requestResponse", 4, "Asleep, sorry".to_string())]);
        // The cache was invalidated by the edit: the next reply reloads, and
        // now the slot says it.
        let r = ensure(&mut f, &mut c, &w, &NONE, now + MIN).unwrap();
        assert_eq!(r.plan, Plan::UsePreferred { slot: 4 });
        assert_eq!(f.loads, 2);
        assert_eq!(f.writes.len(), 1);
    }

    #[test]
    fn edited_again_while_on_cooldown_another_slot_is_written() {
        let now = Instant::now();
        let mut f = Fake::with("response", list(&[(2, "Come in!", 0)]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 2, "Sleeping zzz");
        ensure(&mut f, &mut c, &w, &NONE, now).unwrap();
        // You edit slot 2 in VRChat again (it's still on cooldown from our edit).
        f.lists.get_mut("response").unwrap()[2].message = "Come in!".into();
        c.invalidate("response"); // e.g. the editor; otherwise after the TTL
        let r = ensure(&mut f, &mut c, &w, &NONE, now + MIN).unwrap();
        assert_eq!(r, Ready { slot: 11, plan: Plan::WriteOther { slot: 11 } });
        // From then on slot 11 is found (b), nothing more is written.
        c.invalidate("response");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now + 2 * MIN).unwrap().plan, Plan::UseMatching { slot: 11 });
        assert_eq!(f.writes.len(), 2);
    }

    #[test]
    fn nothing_editable_means_no_slot_and_writes_nothing() {
        let now = Instant::now();
        let mut f = Fake::with("response", all_cooling(45, &[(2, "Come in!", 30)]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 2, "Sleeping zzz");
        let e = ensure(&mut f, &mut c, &w, &NONE, now).unwrap_err();
        assert_eq!(e, NoSlot::Blocked { editable_at: Some(now + 30 * MIN) });
        assert_eq!(e.editable_at(), Some(now + 30 * MIN));
        assert!(e.describe(&w).contains("slot 3 no longer says “Sleeping zzz”"));
        assert!(f.writes.is_empty());
    }

    #[test]
    fn unchecked_replies_touch_nothing() {
        let now = Instant::now();
        let mut f = Fake::with("response", list(&[]));
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 5, "");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now), Ok(Ready { slot: 5, plan: Plan::Unchecked { slot: 5 } }));
        assert_eq!((f.loads, f.writes.len()), (0, 0), "today's behaviour: the slot as it is");
    }

    #[test]
    fn failures_mean_no_slot() {
        let now = Instant::now();
        let w = want(ReplyTarget::Decline, 9, "Not now");
        // Signed out.
        let mut f = Fake::default();
        assert_eq!(ensure(&mut f, &mut SlotCache::default(), &w, &NONE, now), Err(NoSlot::NotSignedIn));
        // The list can't be loaded.
        let mut f = Fake::with("requestResponse", list(&[]));
        f.fail_loads = true;
        assert!(matches!(ensure(&mut f, &mut SlotCache::default(), &w, &NONE, now), Err(NoSlot::LoadFailed(_))));
        // VRChat refuses the edit (cooldown): no slot, and that slot isn't
        // tried again for an hour even though the reloaded list says it's free.
        let mut f = Fake::with("requestResponse", list(&[]));
        f.write_errors.push_back(WriteError { message: "429".into(), cooldown: true });
        let mut c = SlotCache::default();
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now), Err(NoSlot::WriteFailed { slot: 9, error: "429".into() }));
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now + MIN).unwrap().plan, Plan::WriteOther { slot: 11 });
        // A network error isn't a cooldown: the slot may be tried again.
        let mut f = Fake::with("requestResponse", list(&[]));
        f.write_errors.push_back(WriteError { message: "timeout".into(), cooldown: false });
        let mut c = SlotCache::default();
        assert!(ensure(&mut f, &mut c, &w, &NONE, now).is_err());
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now + MIN).unwrap().plan, Plan::RepairPreferred { slot: 9 });
    }

    #[test]
    fn text_vrchat_saves_differently_is_not_sent_or_written_again() {
        let now = Instant::now();
        let mut f = Fake::with("response", list(&[]));
        f.rewrite_to = Some("S****ing zzz".into());
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 2, "Sleeping zzz");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now), Err(NoSlot::Rewritten { slot: 2, stored: "S****ing zzz".into() }));
        // Next time: no edit of another slot, still no slot.
        assert!(matches!(ensure(&mut f, &mut c, &w, &NONE, now + MIN), Err(NoSlot::Rewritten { .. })));
        assert_eq!(f.writes.len(), 1);
        // "Check now" gives it another try.
        c.forget_rewrites("response");
        let _ = ensure(&mut f, &mut c, &w, &NONE, now + 2 * MIN);
        assert_eq!(f.writes.len(), 2);
    }

    #[test]
    fn a_write_answer_without_the_slot_is_checked_by_reloading() {
        let now = Instant::now();
        let mut f = Fake::with("response", list(&[]));
        f.answer_without_slot = true;
        let mut c = SlotCache::default();
        let w = want(ReplyTarget::InviteReply, 2, "Sleeping zzz");
        assert_eq!(ensure(&mut f, &mut c, &w, &NONE, now).unwrap().slot, 2);
        assert_eq!(f.loads, 2);
    }

    // ---- cache ----

    #[test]
    fn cache_is_invalidated_by_edits_and_cleared_on_sign_out() {
        let now = Instant::now();
        let mut c = SlotCache::default();
        assert!(c.needs_load("response", false, now));
        c.store("response", &list(&[]), now);
        assert!(c.fresh("response", now).is_some());
        assert!(!c.needs_load("response", false, now + 4 * MIN));
        assert!(c.needs_load("response", false, now + CACHE_TTL));
        // "Check now" reloads, but not more often than every 15 s.
        assert!(!c.needs_load("response", true, now + Duration::from_secs(5)));
        assert!(c.needs_load("response", true, now + CHECK_MIN_INTERVAL));
        // An edit invalidates: reloaded before use, still shown as last seen.
        c.invalidate("response");
        assert!(c.fresh("response", now).is_none());
        assert!(c.needs_load("response", false, now));
        assert!(c.needs_load("response", true, now));
        assert!(c.last_seen("response").is_some());
        assert!(c.fresh("requestResponse", now).is_none(), "per type");
        // Sign-out forgets the lists, but not our edit times.
        c.note_edit("usr_me", "response", 3, now);
        c.clear();
        assert!(c.last_seen("response").is_none());
        c.store("response", &list(&[]), now);
        assert!(!c.slots("usr_me", "response")[3].editable(now + MIN));
    }

    // ---- the UI view ----

    #[test]
    fn check_view_shows_the_slot_text_and_mismatch() {
        let now = Instant::now();
        let s = slots(&[(2, "Come in!", 0)], now);
        let w = want(ReplyTarget::InviteReply, 2, " Sleeping  zzz ");
        let v = check_view(&w, &NONE, &s, Some(now - 2 * MIN), None, now);
        assert_eq!(v.text, "Sleeping zzz");
        assert_eq!(v.slot_text.as_deref(), Some("Come in!"));
        assert_eq!(v.matches, Some(false));
        assert_eq!(v.plan, PlanView::RepairPreferred { slot: 2 });
        assert_eq!(v.checked_secs_ago, Some(120));
        assert!(v.has_slot());
        // No text: no mismatch to speak of.
        let v = check_view(&want(ReplyTarget::InviteReply, 2, ""), &NONE, &s, Some(now), None, now);
        assert_eq!((v.matches, v.plan), (None, PlanView::Unchecked { slot: 2 }));
        // Never loaded.
        let v = check_view(&w, &NONE, &[], None, Some("Not signed in".into()), now);
        assert_eq!(v.plan, PlanView::Unknown);
        assert!(!v.has_slot());
        let s: Vec<Slot> = all_cooling(30, &[]).iter().map(|m| Slot::from_api(m, now)).collect();
        let v = check_view(&w, &NONE, &s, Some(now), None, now);
        assert!(matches!(v.plan, PlanView::Blocked { editable_at: Some(_) }));
        assert!(!v.has_slot());
    }

    #[test]
    fn unix_times_follow_the_instant() {
        let now = Instant::now();
        let a = unix_at(now + 10 * MIN, now);
        let b = unix_now();
        assert!((a as i64 - b as i64 - 600).abs() <= 1);
    }
}
