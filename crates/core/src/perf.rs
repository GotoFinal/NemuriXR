// Per-phase "Performance" settings: lower the render resolution, frame rate and
// refresh rate while you sleep to cut GPU power. Applied by the desktop engine
// through the `vrctl` helper CLI (never libmonado: the Monado build in use has a
// newer, non-upstream IPC protocol).
//
// This module is the pure part — validation, the vrctl argument lists, and the
// plan of which calls to make (in which order) for a phase transition — so it
// can be unit-tested without running anything.
use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::config::{PerformanceConfig, PerformanceLevel};
use crate::state::SleepPhase;

/// Accepted render-scale percentages (`vrctl scale set <percent>`).
pub const RENDER_SCALE_PERCENT: RangeInclusive<u32> = 10..=500;
/// Accepted frame-rate divisors (`vrctl fps-cap <N>`): 1 = full, 2 = half, 3 = third.
pub const FPS_DIVISOR: RangeInclusive<u32> = 1..=3;
/// (`vrctl dynres suspend|resume` takes no value: Monado's dynamic resolution
/// is told to leave the render scale alone while a sleep phase has set one.)
/// Accepted refresh rates in Hz (`vrctl refresh <hz>`).
pub const REFRESH_HZ: RangeInclusive<u32> = 30..=240;

/// What "unchanged" means when waking restores a setting the Awake phase
/// doesn't specify but a sleep phase changed: full resolution, full frame rate.
/// (There's no neutral refresh rate; set one for Awake to have it restored.)
const NEUTRAL_RENDER_SCALE: u32 = 100;
const NEUTRAL_FPS_DIVISOR: u32 = 1;

/// One vrctl call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PerfStep {
    FpsCap(u32),
    RenderScale(u32),
    RefreshHz(u32),
    /// Have Monado's dynamic resolution leave the render scale alone (true)
    /// or let it work again (false). Does nothing when it is turned off there.
    SuspendDynamicResolution(bool),
}

impl PerfStep {
    /// Validated constructor pieces; None when out of range.
    pub fn fps_cap(n: u32) -> Option<Self> {
        FPS_DIVISOR.contains(&n).then_some(Self::FpsCap(n))
    }
    pub fn render_scale(p: u32) -> Option<Self> {
        RENDER_SCALE_PERCENT.contains(&p).then_some(Self::RenderScale(p))
    }
    pub fn refresh_hz(hz: u32) -> Option<Self> {
        REFRESH_HZ.contains(&hz).then_some(Self::RefreshHz(hz))
    }

    /// The vrctl arguments: fixed subcommand words plus one validated integer.
    pub fn args(&self) -> Vec<String> {
        match *self {
            Self::FpsCap(n) => vec!["fps-cap".into(), n.to_string()],
            Self::RenderScale(p) => vec!["scale".into(), "set".into(), p.to_string()],
            Self::RefreshHz(hz) => vec!["refresh".into(), hz.to_string()],
            Self::SuspendDynamicResolution(true) => vec!["dynres".into(), "suspend".into()],
            Self::SuspendDynamicResolution(false) => vec!["dynres".into(), "resume".into()],
        }
    }
}

/// What NemuriXR last applied (and so would need to undo on wake). `None` =
/// not changed by us. Also published in the live state for the UIs.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PerfApplied {
    pub render_scale_percent: Option<u32>,
    pub fps_divisor: Option<u32>,
    pub refresh_hz: Option<u32>,
    /// We told Monado's dynamic resolution to keep its hands off the render
    /// scale, so that the one we set for a sleep phase stays.
    pub dynres_suspended: bool,
}

impl PerfApplied {
    pub fn record(&mut self, step: PerfStep) {
        match step {
            PerfStep::FpsCap(n) => self.fps_divisor = Some(n),
            PerfStep::RenderScale(p) => self.render_scale_percent = Some(p),
            PerfStep::RefreshHz(hz) => self.refresh_hz = Some(hz),
            PerfStep::SuspendDynamicResolution(on) => self.dynres_suspended = on,
        }
    }
}

impl PerformanceConfig {
    pub fn level(&self, phase: SleepPhase) -> PerformanceLevel {
        match phase {
            SleepPhase::Awake => self.on_wake,
            SleepPhase::Prepare => self.on_prepare,
            SleepPhase::Sleep => self.on_sleep,
        }
    }
}

fn depth(p: SleepPhase) -> u8 {
    match p {
        SleepPhase::Awake => 0,
        SleepPhase::Prepare => 1,
        SleepPhase::Sleep => 2,
    }
}

/// A planned transition: the steps to run, plus any configured values that
/// were rejected as out of range (to report).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PerfPlan {
    pub steps: Vec<PerfStep>,
    pub rejected: Vec<String>,
}

/// Plan the vrctl calls for going `from` → `to`.
///
/// - A phase's `None` means "don't change" — except when waking (`to` is
///   Awake): anything we changed earlier (`applied`) and Awake leaves unset is
///   put back to full resolution / full frame rate, so a night never leaves the
///   headset degraded.
/// - With the feature disabled nothing is changed, but waking still undoes
///   what was applied before it was switched off. `force` (the desktop's
///   "Apply now" preview) ignores the switch.
/// - Order: going deeper into sleep → fps cap, render scale, refresh rate;
///   coming back (waking, or Sleep → Prepare) → the reverse.
/// - A render scale set for a sleep phase would be moved again by Monado's
///   dynamic resolution, so that is suspended first, and let go of last when
///   waking (after the scale is back).
pub fn plan(cfg: &PerformanceConfig, from: SleepPhase, to: SleepPhase, applied: &PerfApplied, force: bool) -> PerfPlan {
    let mut out = PerfPlan::default();
    let waking = to == SleepPhase::Awake;
    let active = cfg.enabled || force;
    if !active && !waking {
        return out;
    }
    let lvl = if active { cfg.level(to) } else { PerformanceLevel::default() };

    let mut fps = None;
    let mut scale = None;
    let mut refresh = None;
    match lvl.fps_divisor {
        Some(n) => match PerfStep::fps_cap(n) {
            Some(s) => fps = Some(s),
            None => out.rejected.push(format!("frame-rate divisor {n} (allowed {}–{})", FPS_DIVISOR.start(), FPS_DIVISOR.end())),
        },
        None if waking && applied.fps_divisor.is_some_and(|n| n != NEUTRAL_FPS_DIVISOR) => {
            fps = Some(PerfStep::FpsCap(NEUTRAL_FPS_DIVISOR));
        }
        None => {}
    }
    match lvl.render_scale_percent {
        Some(p) => match PerfStep::render_scale(p) {
            Some(s) => scale = Some(s),
            None => out.rejected.push(format!(
                "render scale {p}% (allowed {}–{}%)",
                RENDER_SCALE_PERCENT.start(),
                RENDER_SCALE_PERCENT.end()
            )),
        },
        None if waking && applied.render_scale_percent.is_some_and(|p| p != NEUTRAL_RENDER_SCALE) => {
            scale = Some(PerfStep::RenderScale(NEUTRAL_RENDER_SCALE));
        }
        None => {}
    }
    // (No neutral refresh rate to fall back to: only an explicit value is set.)
    if let Some(hz) = lvl.refresh_hz {
        match PerfStep::refresh_hz(hz) {
            Some(s) => refresh = Some(s),
            None => out.rejected.push(format!("refresh rate {hz} Hz (allowed {}–{} Hz)", REFRESH_HZ.start(), REFRESH_HZ.end())),
        }
    }

    let suspend = (!waking && scale.is_some() && !applied.dynres_suspended).then_some(PerfStep::SuspendDynamicResolution(true));
    let resume = (waking && applied.dynres_suspended).then_some(PerfStep::SuspendDynamicResolution(false));

    let deeper = depth(to) > depth(from) || (force && depth(to) == depth(from) && to != SleepPhase::Awake);
    let order = if deeper { [suspend, fps, scale, refresh, resume] } else { [suspend, refresh, scale, fps, resume] };
    out.steps = order.into_iter().flatten().collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use SleepPhase::*;

    fn cfg() -> PerformanceConfig {
        let mut c = PerformanceConfig { enabled: true, ..Default::default() };
        c.on_wake = PerformanceLevel { render_scale_percent: Some(130), fps_divisor: Some(1), refresh_hz: Some(90) };
        c.on_sleep = PerformanceLevel { render_scale_percent: Some(50), fps_divisor: Some(2), refresh_hz: Some(75) };
        c
    }

    #[test]
    fn default_changes_nothing() {
        let c = PerformanceConfig::default();
        assert!(!c.enabled);
        assert_eq!(plan(&c, Awake, Sleep, &PerfApplied::default(), false), PerfPlan::default());
        assert_eq!(plan(&c, Sleep, Awake, &PerfApplied::default(), false), PerfPlan::default());
    }

    #[test]
    fn sleep_order_is_fps_scale_refresh_and_waking_reverses() {
        let c = cfg();
        let p = plan(&c, Awake, Sleep, &PerfApplied::default(), false);
        assert_eq!(
            p.steps,
            vec![PerfStep::SuspendDynamicResolution(true), PerfStep::FpsCap(2), PerfStep::RenderScale(50), PerfStep::RefreshHz(75)]
        );
        let p = plan(&c, Sleep, Awake, &PerfApplied::default(), false);
        assert_eq!(p.steps, vec![PerfStep::RefreshHz(90), PerfStep::RenderScale(130), PerfStep::FpsCap(1)]);
    }

    #[test]
    fn none_means_unchanged_but_waking_undoes_what_we_did() {
        let mut c = cfg();
        c.on_wake = PerformanceLevel::default();
        c.on_prepare = PerformanceLevel { render_scale_percent: None, fps_divisor: Some(3), refresh_hz: None };
        // Prepare only touches the frame rate.
        assert_eq!(plan(&c, Awake, Prepare, &PerfApplied::default(), false).steps, vec![PerfStep::FpsCap(3)]);
        // Waking with nothing set for Awake restores what was changed (no
        // neutral refresh rate exists, so that one is left alone).
        let applied = PerfApplied { render_scale_percent: Some(50), fps_divisor: Some(2), refresh_hz: Some(75), ..Default::default() };
        assert_eq!(plan(&c, Sleep, Awake, &applied, false).steps, vec![PerfStep::RenderScale(100), PerfStep::FpsCap(1)]);
        // Nothing applied → nothing to undo.
        assert!(plan(&c, Sleep, Awake, &PerfApplied::default(), false).steps.is_empty());
    }

    #[test]
    fn disabled_still_restores_on_wake_only() {
        let mut c = cfg();
        c.enabled = false;
        let applied = PerfApplied { render_scale_percent: Some(50), fps_divisor: Some(2), refresh_hz: None, ..Default::default() };
        assert!(plan(&c, Awake, Sleep, &applied, false).steps.is_empty());
        assert_eq!(plan(&c, Sleep, Awake, &applied, false).steps, vec![PerfStep::RenderScale(100), PerfStep::FpsCap(1)]);
        // The preview ignores the switch.
        assert_eq!(plan(&c, Awake, Sleep, &PerfApplied::default(), true).steps.len(), 4);
    }

    #[test]
    fn out_of_range_values_are_rejected_not_run() {
        let mut c = cfg();
        c.on_sleep = PerformanceLevel { render_scale_percent: Some(5), fps_divisor: Some(9), refresh_hz: Some(1000) };
        let p = plan(&c, Awake, Sleep, &PerfApplied::default(), false);
        assert!(p.steps.is_empty());
        assert_eq!(p.rejected.len(), 3);
    }

    #[test]
    fn dynamic_resolution_is_suspended_around_a_sleep_render_scale() {
        let c = cfg();
        let mut applied = PerfApplied::default();

        // Going to sleep: suspended before the scale is set, once.
        let p = plan(&c, Awake, Sleep, &applied, false);
        assert_eq!(p.steps.first(), Some(&PerfStep::SuspendDynamicResolution(true)));
        for s in p.steps {
            applied.record(s);
        }
        assert!(applied.dynres_suspended);
        assert!(!plan(&c, Sleep, Prepare, &applied, false).steps.contains(&PerfStep::SuspendDynamicResolution(true)));

        // Waking: let go of last, after the scale is back.
        let p = plan(&c, Sleep, Awake, &applied, false);
        assert_eq!(p.steps.last(), Some(&PerfStep::SuspendDynamicResolution(false)));
        assert!(p.steps.contains(&PerfStep::RenderScale(130)));
        for s in p.steps {
            applied.record(s);
        }
        assert!(!applied.dynres_suspended);
        assert!(!plan(&c, Prepare, Awake, &applied, false).steps.contains(&PerfStep::SuspendDynamicResolution(false)));

        // Switched off while asleep: waking still lets go of it.
        let mut off = cfg();
        off.enabled = false;
        let asleep = PerfApplied { render_scale_percent: Some(50), dynres_suspended: true, ..Default::default() };
        assert_eq!(plan(&off, Sleep, Awake, &asleep, false).steps, vec![PerfStep::RenderScale(100), PerfStep::SuspendDynamicResolution(false)]);

        // A sleep phase that leaves the scale alone leaves dynamic resolution alone too.
        let mut no_scale = cfg();
        no_scale.on_sleep.render_scale_percent = None;
        assert!(!plan(&no_scale, Awake, Sleep, &PerfApplied::default(), false).steps.contains(&PerfStep::SuspendDynamicResolution(true)));
    }

    #[test]
    fn args_are_fixed_words_plus_one_integer() {
        assert_eq!(PerfStep::RenderScale(75).args(), ["scale", "set", "75"]);
        assert_eq!(PerfStep::FpsCap(2).args(), ["fps-cap", "2"]);
        assert_eq!(PerfStep::RefreshHz(90).args(), ["refresh", "90"]);
        assert_eq!(PerfStep::SuspendDynamicResolution(true).args(), ["dynres", "suspend"]);
        assert_eq!(PerfStep::SuspendDynamicResolution(false).args(), ["dynres", "resume"]);
        assert!(PerfStep::render_scale(9).is_none() && PerfStep::render_scale(501).is_none());
        assert!(PerfStep::fps_cap(0).is_none() && PerfStep::fps_cap(4).is_none());
    }
}
