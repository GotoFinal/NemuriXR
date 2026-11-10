// Every avatar parameter NemuriXR has come across — from VRChat's OSCQuery
// avatar tree, from the OSC VRChat sends, and from what scripts send — with its
// type, when it was last seen and on which avatar. Unlike `ParamStore` (the
// current avatar only, while scripts run) it outlives avatar changes and
// restarts (saved as JSON in NemuriXR's state folder), so parameter fields can
// suggest names you've used before.
//
// `suggest` ranks names against what you've typed:
//
//  - the query is cut into pieces at case changes, digits and separators
//    (`eyClo` → `ey` `Clo`; `eye closed` → `eye` `closed`);
//  - a name is cut into words the same way (`FT/v2/EyeClosedLeft` → FT v 2
//    Eye Closed Left; `VRCFaceBlendH` → VRC Face Blend H);
//  - every piece must match the start of a word, in order (a piece typed
//    without breaks may also cover several words: `eyeclo` = Eye + Clo…);
//    failing that, a plain substring match counts, ranked lowest;
//  - names with a `$` (Modular Avatar's `…$synthetic$…` drivers) aren't
//    suggested at all unless the query has a `$` or "synth" in it;
//  - other tool-made names (an `Internal` path segment) come after every
//    hand-made match, unless you typed the whole name;
//  - ties go to parameters on the current avatar, then to the most recently
//    seen.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::value::ParamType;

/// Most parameters remembered (the least recently seen go first).
pub const MAX_ENTRIES: usize = 5000;
/// Longest parameter name kept.
pub const MAX_NAME: usize = 128;
/// Longest query looked at.
const MAX_QUERY: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(rename = "type")]
    pub ty: ParamType,
    pub last_seen_ms: i64,
    /// The avatar it was last seen on (`avtr_…`), if known.
    #[serde(default)]
    pub avatar: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    current_avatar: Option<String>,
    #[serde(default)]
    params: HashMap<String, Entry>,
}

struct Inner {
    data: Saved,
    dirty: bool,
    last_save: Option<Instant>,
}

pub struct ParamCatalog {
    path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

/// One suggestion.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Suggestion {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: ParamType,
    pub last_seen_ms: i64,
    /// On the avatar you're wearing now.
    pub on_avatar: bool,
    /// Matched character ranges `[start, end)` in `name` (char indices), for highlighting.
    pub hits: Vec<(usize, usize)>,
}

impl ParamCatalog {
    /// An empty catalog that's never saved (tests).
    pub fn in_memory() -> Self {
        ParamCatalog { path: None, inner: Mutex::new(Inner { data: Saved::default(), dirty: false, last_save: None }) }
    }

    /// Load from `path` (missing or unreadable: start empty); `save` writes there.
    pub fn load(path: PathBuf) -> Self {
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| match serde_json::from_str::<Saved>(&t) {
                Ok(s) => Some(s),
                Err(e) => {
                    log::warn!("{}: {e}; starting a new parameter list", path.display());
                    None
                }
            })
            .unwrap_or_default();
        ParamCatalog { path: Some(path), inner: Mutex::new(Inner { data, dirty: false, last_save: None }) }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().data.params.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, name: &str) -> Option<Entry> {
        self.inner.lock().unwrap().data.params.get(name).cloned()
    }

    pub fn current_avatar(&self) -> Option<String> {
        self.inner.lock().unwrap().data.current_avatar.clone()
    }

    /// You switched to `avatar_id`.
    pub fn avatar_changed(&self, avatar_id: &str) {
        let mut g = self.inner.lock().unwrap();
        if g.data.current_avatar.as_deref() != Some(avatar_id) {
            g.data.current_avatar = Some(avatar_id.to_string());
            g.dirty = true;
        }
    }

    /// A parameter was sent or received just now (on the current avatar).
    pub fn seen(&self, name: &str, ty: ParamType, now_ms: i64) {
        if !valid_name(name) {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        let avatar = g.data.current_avatar.clone();
        upsert(&mut g.data.params, name, ty, now_ms, avatar);
        g.dirty = true;
    }

    /// The parameters VRChat lists for `avatar_id` (OSCQuery). The avatar
    /// becomes the current one.
    pub fn listed(&self, avatar_id: Option<&str>, params: impl IntoIterator<Item = (String, ParamType)>, now_ms: i64) {
        let mut g = self.inner.lock().unwrap();
        if let Some(a) = avatar_id {
            g.data.current_avatar = Some(a.to_string());
        }
        let avatar = g.data.current_avatar.clone();
        for (name, ty) in params {
            if valid_name(&name) {
                upsert(&mut g.data.params, &name, ty, now_ms, avatar.clone());
            }
        }
        g.dirty = true;
        if g.data.params.len() > MAX_ENTRIES {
            let mut by_age: Vec<(i64, String)> = g.data.params.iter().map(|(k, e)| (e.last_seen_ms, k.clone())).collect();
            by_age.sort();
            let extra = g.data.params.len() - MAX_ENTRIES;
            for (_, k) in by_age.into_iter().take(extra) {
                g.data.params.remove(&k);
            }
        }
    }

    /// Write to disk if something changed and the last write is at least
    /// `min_interval` ago (`Duration::ZERO` = now). Temp file + rename.
    pub fn save(&self, min_interval: Duration) {
        let Some(path) = &self.path else { return };
        let json = {
            let mut g = self.inner.lock().unwrap();
            if !g.dirty || g.last_save.is_some_and(|t| t.elapsed() < min_interval) {
                return;
            }
            g.dirty = false;
            g.last_save = Some(Instant::now());
            match serde_json::to_vec(&g.data) {
                Ok(j) => j,
                Err(e) => {
                    log::warn!("parameter list: {e}");
                    return;
                }
            }
        };
        if let Err(e) = write_atomic(path, &json) {
            log::warn!("can't write {}: {e}", path.display());
        }
    }

    /// The best `limit` matches for `query` (everything, by recency, when
    /// `query` is empty).
    pub fn suggest(&self, query: &str, limit: usize) -> Vec<Suggestion> {
        let g = self.inner.lock().unwrap();
        let current = g.data.current_avatar.as_deref();
        let q: String = query.trim().chars().take(MAX_QUERY).collect();
        let pieces = split_query(&q);
        let ql = q.to_lowercase();
        let want_synthetic = ql.contains('$') || ql.contains("synth");
        let mut scored: Vec<(Score, Suggestion)> = g
            .data
            .params
            .iter()
            .filter_map(|(name, e)| {
                if !want_synthetic && name.contains('$') {
                    return None;
                }
                let (rank, hits) = if pieces.is_empty() { (0, Vec::new()) } else { rank(name, &q, &pieces)? };
                let on_avatar = current.is_some() && e.avatar.as_deref() == current;
                let score = Score { rank, generated: generated(name), on_avatar, last_seen_ms: e.last_seen_ms, len: name.len() };
                Some((score, Suggestion { name: name.clone(), ty: e.ty, last_seen_ms: e.last_seen_ms, on_avatar, hits }))
            })
            .collect();
        scored.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.name.cmp(&y.name)));
        scored.into_iter().take(limit).map(|(_, s)| s).collect()
    }
}

fn upsert(map: &mut HashMap<String, Entry>, name: &str, ty: ParamType, now_ms: i64, avatar: Option<String>) {
    match map.get_mut(name) {
        Some(e) => {
            e.ty = ty;
            e.last_seen_ms = e.last_seen_ms.max(now_ms);
            if avatar.is_some() {
                e.avatar = avatar;
            }
        }
        None => {
            map.insert(name.to_string(), Entry { ty, last_seen_ms: now_ms, avatar });
        }
    }
}

/// Made by an avatar tool rather than by hand (ranked after hand-made names).
fn generated(name: &str) -> bool {
    name.contains('$') || name.split('/').any(|seg| seg.eq_ignore_ascii_case("internal"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(|c| c.is_control())
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Lower sorts first.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Score {
    rank: u32,
    generated: bool,
    on_avatar: bool,
    last_seen_ms: i64,
    len: usize,
}

impl Ord for Score {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // Exact name first; then hand-made before tool-generated, whatever the match.
        (self.rank != 0)
            .cmp(&(o.rank != 0))
            .then(self.generated.cmp(&o.generated))
            .then(self.rank.cmp(&o.rank))
            .then(o.on_avatar.cmp(&self.on_avatar))
            .then(o.last_seen_ms.cmp(&self.last_seen_ms))
            .then(self.len.cmp(&o.len))
    }
}

impl PartialOrd for Score {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

// ---- matching -------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Lower,
    Upper,
    Digit,
    Other,
}

fn class(c: char) -> Class {
    if c.is_ascii_digit() {
        Class::Digit
    } else if c.is_uppercase() {
        Class::Upper
    } else if c.is_alphanumeric() {
        Class::Lower
    } else {
        Class::Other
    }
}

/// Words of `s` as (start, end) char ranges: split at separators, digit runs,
/// lower→upper changes, and before the last capital of a run of capitals
/// followed by a lowercase letter (`VRCFace` → VRC Face).
fn words(chars: &[char]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..chars.len() {
        let c = class(chars[i]);
        if c == Class::Other {
            if let Some(s) = start.take() {
                out.push((s, i));
            }
            continue;
        }
        if let Some(s) = start {
            let p = class(chars[i - 1]);
            let next_lower = chars.get(i + 1).is_some_and(|n| class(*n) == Class::Lower);
            let brk = (p == Class::Digit) != (c == Class::Digit)
                || (p == Class::Lower && c == Class::Upper)
                || (p == Class::Upper && c == Class::Upper && next_lower);
            if brk {
                out.push((s, i));
                start = Some(i);
            }
        } else {
            start = Some(i);
        }
    }
    if let Some(s) = start {
        out.push((s, chars.len()));
    }
    out
}

/// The query's pieces, lowercased.
fn split_query(q: &str) -> Vec<String> {
    let chars: Vec<char> = q.chars().collect();
    words(&chars).into_iter().map(|(a, b)| chars[a..b].iter().collect::<String>().to_lowercase()).collect()
}

fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// (rank, highlighted ranges), or `None` if `name` doesn't match. Ranks:
/// 0 exact, 1 prefix, 2 word starts in a row, 3 word starts with gaps,
/// 4 substring.
fn rank(name: &str, query: &str, pieces: &[String]) -> Option<(u32, Vec<(usize, usize)>)> {
    let nchars: Vec<char> = name.chars().collect();
    let nl: Vec<char> = nchars.iter().map(|c| lower(*c)).collect();
    let ql: Vec<char> = query.chars().map(lower).collect();
    if nl == ql {
        return Some((0, vec![(0, nchars.len())]));
    }
    if nl.starts_with(&ql) {
        return Some((1, vec![(0, ql.len())]));
    }
    let ws = words(&nchars);
    let pcs: Vec<Vec<char>> = pieces.iter().map(|p| p.chars().collect()).collect();
    let mut memo = HashMap::new();
    if let Some((gaps, hits)) = match_pieces(&nl, &ws, &pcs, 0, 0, 0, &mut memo) {
        return Some((if gaps == 0 { 2 } else { 3 }, merge(hits)));
    }
    // Substring of the separator-free name (`closedl` in Eye/Closed_Left).
    let flat: Vec<(usize, char)> = nl.iter().copied().enumerate().filter(|(_, c)| class(*c) != Class::Other).collect();
    let needle: Vec<char> = pcs.concat();
    if needle.is_empty() || needle.len() > flat.len() {
        return None;
    }
    (0..=flat.len() - needle.len()).find(|&i| flat[i..i + needle.len()].iter().map(|(_, c)| *c).eq(needle.iter().copied())).map(
        |i| {
            let hits = flat[i..i + needle.len()].iter().map(|(at, _)| (*at, at + 1)).collect();
            (4, merge(hits))
        },
    )
}

type Memo = HashMap<(usize, usize, usize), Option<(u32, Vec<(usize, usize)>)>>;

/// Match pieces[p][off..] and the rest, each chunk a prefix of a word at or
/// after word `w`. A piece may be split over several words, but a chunk never
/// crosses into the next piece. Returns the fewest skipped words (gaps) and
/// the matched ranges.
fn match_pieces(
    nl: &[char],
    ws: &[(usize, usize)],
    pcs: &[Vec<char>],
    p: usize,
    off: usize,
    w: usize,
    memo: &mut Memo,
) -> Option<(u32, Vec<(usize, usize)>)> {
    if p == pcs.len() {
        return Some((0, Vec::new()));
    }
    if let Some(r) = memo.get(&(p, off, w)) {
        return r.clone();
    }
    let rest = &pcs[p][off..];
    let mut best: Option<(u32, Vec<(usize, usize)>)> = None;
    for (wi, &(ws_, we)) in ws.iter().enumerate().skip(w) {
        let word = &nl[ws_..we];
        let common = word.iter().zip(rest).take_while(|(a, b)| a == b).count();
        // Longest chunk first: fewer words used.
        for k in (1..=common).rev() {
            let (np, noff) = if k == rest.len() { (p + 1, 0) } else { (p, off + k) };
            if let Some((gaps, mut hits)) = match_pieces(nl, ws, pcs, np, noff, wi + 1, memo) {
                let gaps = gaps + (wi - w) as u32 * u32::from(p > 0 || off > 0);
                if best.as_ref().is_none_or(|(g, _)| gaps < *g) {
                    hits.insert(0, (ws_, ws_ + k));
                    best = Some((gaps, hits));
                }
                break;
            }
        }
        if best.as_ref().is_some_and(|(g, _)| *g == 0) {
            break;
        }
    }
    memo.insert((p, off, w), best.clone());
    best
}

fn merge(mut hits: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    hits.sort();
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (a, b) in hits {
        match out.last_mut() {
            Some(l) if l.1 == a => l.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(c: &ParamCatalog, q: &str) -> Vec<String> {
        c.suggest(q, 50).into_iter().map(|s| s.name).collect()
    }

    fn cat(list: &[&str]) -> ParamCatalog {
        let c = ParamCatalog::in_memory();
        c.listed(Some("avtr_a"), list.iter().map(|n| (n.to_string(), ParamType::Bool)), 1000);
        c
    }

    #[test]
    fn words_split_like_identifiers() {
        let w = |s: &str| {
            let ch: Vec<char> = s.chars().collect();
            words(&ch).into_iter().map(|(a, b)| ch[a..b].iter().collect::<String>()).collect::<Vec<_>>()
        };
        assert_eq!(w("FT/v2/EyeClosedLeft"), ["FT", "v", "2", "Eye", "Closed", "Left"]);
        assert_eq!(w("VRCFaceBlendH"), ["VRC", "Face", "Blend", "H"]);
        assert_eq!(w("SB_ResetBra"), ["SB", "Reset", "Bra"]);
        assert_eq!(w("eye closed"), ["eye", "closed"]);
        assert_eq!(split_query("eyClo"), ["ey", "clo"]);
    }

    #[test]
    fn partial_words_in_order() {
        let c = cat(&["EyeClosedLeft", "FT/v2/EyeClosedRight", "ClosedEye", "EyeLidLeft", "Eye_Closed", "MouthClosed", "eyeclosedx"]);
        let r = names(&c, "eyClo");
        assert!(r.contains(&"EyeClosedLeft".into()) && r.contains(&"FT/v2/EyeClosedRight".into()) && r.contains(&"Eye_Closed".into()));
        assert!(!r.contains(&"ClosedEye".into()), "order matters: {r:?}");
        assert!(!r.contains(&"EyeLidLeft".into()) && !r.contains(&"MouthClosed".into()));
        // Typed without breaks, still split over words.
        assert!(names(&c, "eyeclo").contains(&"EyeClosedLeft".into()));
        assert!(names(&c, "eye closed").contains(&"Eye_Closed".into()));
        // Initials.
        assert!(names(&c, "ecl").contains(&"EyeClosedLeft".into()));
    }

    #[test]
    fn ranking_exact_prefix_words_gaps_substring_then_recency() {
        let c = ParamCatalog::in_memory();
        c.listed(Some("avtr_a"), [("Seiso".to_string(), ParamType::Bool), ("SeisoMode".into(), ParamType::Bool)], 1000);
        c.listed(Some("avtr_a"), [("ModeSeiso".to_string(), ParamType::Int)], 1000);
        c.listed(Some("avtr_a"), [("XseisoY".to_string(), ParamType::Bool), ("BigSeisoMode".into(), ParamType::Bool)], 1000);
        assert_eq!(names(&c, "seiso"), ["Seiso", "SeisoMode", "ModeSeiso", "BigSeisoMode", "XseisoY"]);
        // Same rank: the more recently seen first.
        c.seen("BigSeisoMode", ParamType::Bool, 5000);
        assert_eq!(names(&c, "seiso")[2..4], ["BigSeisoMode", "ModeSeiso"]);
        // Substring anywhere, ignoring separators.
        let c = cat(&["Eye/Closed_Left"]);
        let s = c.suggest("osedl", 5);
        assert_eq!(s[0].name, "Eye/Closed_Left");
        assert_eq!(s[0].hits, [(6, 10), (11, 12)]);
        assert!(names(&c, "zzz").is_empty());
    }

    #[test]
    fn current_avatar_first_and_empty_query_by_recency() {
        let c = ParamCatalog::in_memory();
        c.listed(Some("avtr_old"), [("OldFlag".to_string(), ParamType::Bool)], 9000);
        c.listed(Some("avtr_new"), [("NewFlag".to_string(), ParamType::Float)], 1000);
        c.seen("NewOther", ParamType::Int, 2000);
        let s = c.suggest("", 10);
        assert_eq!(s.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["NewOther", "NewFlag", "OldFlag"]);
        assert!(s[0].on_avatar && !s[2].on_avatar);
        assert_eq!(names(&c, "flag"), ["NewFlag", "OldFlag"]);
        assert_eq!(c.get("NewFlag").unwrap().ty, ParamType::Float);
    }

    #[test]
    fn highlights_and_persistence() {
        let c = cat(&["FT/v2/EyeClosedLeft"]);
        assert_eq!(c.suggest("eyClo", 1)[0].hits, [(6, 8), (9, 12)]);

        let path = std::env::temp_dir().join(format!("nemurixr-catalog-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c = ParamCatalog::load(path.clone());
        c.listed(Some("avtr_a"), [("A".to_string(), ParamType::Int)], 7);
        c.save(Duration::ZERO);
        let back = ParamCatalog::load(path.clone());
        assert_eq!(back.get("A"), Some(Entry { ty: ParamType::Int, last_seen_ms: 7, avatar: Some("avtr_a".into()) }));
        assert_eq!(back.current_avatar().as_deref(), Some("avtr_a"));
        std::fs::write(&path, "not json").unwrap();
        assert!(ParamCatalog::load(path.clone()).is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn tool_generated_names_come_after_hand_made_ones() {
        let c = ParamCatalog::in_memory();
        c.listed(Some("avtr_a"), [("ModularAvatar$synthetic$bool$8236".to_string(), ParamType::Bool)], 9000);
        c.listed(Some("avtr_a"), [("Togglify/Internal/Radial/Tag".to_string(), ParamType::Float)], 9000);
        c.listed(Some("avtr_a"), [("Seated".to_string(), ParamType::Bool)], 1000);
        // `$` names are hidden; Internal ones come last.
        assert_eq!(names(&c, ""), ["Seated", "Togglify/Internal/Radial/Tag"]);

        // A word match in a hand-made name beats a prefix match in a generated one.
        c.listed(Some("avtr_a"), [("SeisoMode".to_string(), ParamType::Bool), ("FT/v2/ModeX".into(), ParamType::Bool)], 1000);
        c.listed(Some("avtr_a"), [("Togglify/Internal/Mod".to_string(), ParamType::Bool)], 1000);
        assert_eq!(names(&c, "Mod"), ["SeisoMode", "FT/v2/ModeX", "Togglify/Internal/Mod"]);
        // Asked for: a `$` or "synth" in the query shows them.
        assert!(names(&c, "Mod$").contains(&"ModularAvatar$synthetic$bool$8236".to_string()));
        assert_eq!(names(&c, "synth"), ["ModularAvatar$synthetic$bool$8236"]);
        assert_eq!(names(&c, "modularavatar$synthetic$bool$8236")[0], "ModularAvatar$synthetic$bool$8236");
    }

    #[test]
    fn oldest_entries_are_dropped_over_the_cap() {
        let c = ParamCatalog::in_memory();
        c.listed(None, (0..MAX_ENTRIES + 10).map(|i| (format!("P{i}"), ParamType::Bool)).collect::<Vec<_>>(), 1);
        c.listed(None, [("Newest".to_string(), ParamType::Bool)], 2);
        assert_eq!(c.len(), MAX_ENTRIES);
        assert!(c.get("Newest").is_some());
    }
}
