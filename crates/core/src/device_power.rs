// Low battery: turn wireless controllers and trackers off while you sleep, so
// a battery that is nearly empty isn't run flat overnight.
//
// Only in the Sleep phase, with two thresholds. A low battery (30 % by default)
// is left on until you have been asleep for `min_sleep_minutes` (1 hour by
// default): the tracker still poses your avatar while people are around. A
// critical one (15 %) is turned off as soon as you are asleep. What the game
// sees of a device that is off is Monado's "hold pose when off": its last pose
// (`hold_pose`, the default) or an untracked device.
//
// This module is the pure part: which devices count, and what to do with each
// one over the polls of one sleep (`Watch`). The desktop engine reads the
// devices and turns them off through libmonado (`mnd_root_power_off_device`,
// the NemuriXR Monado build's API 1.16).
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::DevicePowerConfig;
use crate::state::SleepPhase;

/// Accepted "battery is low" thresholds, in percent.
pub const BATTERY_PERCENT: RangeInclusive<u8> = 1..=50;
pub const DEFAULT_BATTERY_PERCENT: u8 = 30;
/// Accepted "battery is critical" thresholds, in percent (0 = none).
pub const CRITICAL_PERCENT: RangeInclusive<u8> = 0..=50;
pub const DEFAULT_CRITICAL_PERCENT: u8 = 15;
/// Accepted delays since sleep mode was switched on, in minutes (0 = none).
pub const MIN_SLEEP_MINUTES: RangeInclusive<u32> = 0..=720;
pub const DEFAULT_MIN_SLEEP_MINUTES: u32 = 60;

/// A device has to read low on this many polls in a row before it is turned
/// off: one odd reading does nothing.
pub const CONFIRM_POLLS: u32 = 2;
/// How often a device that stays on after being told to turn off is told
/// again, per sleep.
pub const MAX_ATTEMPTS: u32 = 3;

/// What a device is, from libmonado's `MND_PROPERTY_DEVICE_TYPE_U32`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Controller,
    Tracker,
}

impl DeviceKind {
    /// From a `mnd_device_type_t` and whether Monado can turn the device off:
    /// hand controllers (right 2, left 3, any 4) and generic trackers (6).
    /// Monado's lighthouse driver leaves the type of a tracker unknown (0)
    /// unless the tracker says what it is for (seen with Tundra trackers), so
    /// a device of unknown type that can be turned off, which only wireless
    /// lighthouse devices can, is a tracker too. Nothing else is turned off.
    pub fn from_monado(device_type: u32, can_power_off: bool) -> Option<Self> {
        match device_type {
            2..=4 => Some(DeviceKind::Controller),
            6 => Some(DeviceKind::Tracker),
            0 if can_power_off => Some(DeviceKind::Tracker),
            _ => None,
        }
    }
}

/// One device as read in one poll.
#[derive(Clone, PartialEq, Debug)]
pub struct Reading {
    /// Identifies the device over polls (indices move when Monado restarts).
    pub serial: String,
    pub kind: Option<DeviceKind>,
    /// Powered on and linked.
    pub connected: bool,
    /// Monado can turn it off.
    pub can_power_off: bool,
    /// Battery charge in percent, if the device reports one.
    pub battery_percent: Option<u8>,
    pub charging: bool,
}

/// A battery charge of 0–1 as a percent (`None` for a reading that is no number).
pub fn charge_to_percent(charge: f32) -> Option<u8> {
    charge.is_finite().then(|| (charge.clamp(0.0, 1.0) * 100.0).round() as u8)
}

impl DevicePowerConfig {
    /// The low threshold in use (a hand-edited config can't take it out of range).
    pub fn threshold_percent(&self) -> u8 {
        self.battery_percent.clamp(*BATTERY_PERCENT.start(), *BATTERY_PERCENT.end())
    }

    /// The critical threshold in use, if there is one: never above the low one.
    pub fn critical_threshold(&self) -> Option<u8> {
        let c = self.critical_percent.min(*CRITICAL_PERCENT.end()).min(self.threshold_percent());
        (c > 0).then_some(c)
    }

    /// The delay in use.
    pub fn min_sleep(&self) -> Duration {
        let minutes = self.min_sleep_minutes.clamp(*MIN_SLEEP_MINUTES.start(), *MIN_SLEEP_MINUTES.end());
        Duration::from_secs(u64::from(minutes) * 60)
    }

    /// The battery percent at or below which devices are turned off right
    /// now, if any are: the low threshold once you have been asleep for the
    /// delay, the critical one before that, nothing while the feature is off
    /// or you are not asleep. `asleep_for` is the time since the Sleep phase
    /// began (`None` when not in it).
    pub fn threshold_now(&self, phase: SleepPhase, asleep_for: Option<Duration>) -> Option<u8> {
        if !self.enabled || phase != SleepPhase::Sleep {
            return None;
        }
        if asleep_for? >= self.min_sleep() {
            Some(self.threshold_percent())
        } else {
            self.critical_threshold()
        }
    }

    /// `r` is a device this feature turns off, and its battery is at or below
    /// `threshold`. A device on a charger is left alone whatever it reads.
    pub fn is_at_or_below(&self, r: &Reading, threshold: u8) -> bool {
        let wanted = match r.kind {
            Some(DeviceKind::Controller) => self.controllers,
            Some(DeviceKind::Tracker) => self.trackers,
            None => false,
        };
        wanted && r.connected && r.can_power_off && !r.charging && r.battery_percent.is_some_and(|p| p <= threshold)
    }

    /// Low: turned off once you have been asleep for the delay.
    pub fn is_low(&self, r: &Reading) -> bool {
        self.is_at_or_below(r, self.threshold_percent())
    }

    /// Critical: turned off as soon as you are asleep.
    pub fn is_critical(&self, r: &Reading) -> bool {
        self.critical_threshold().is_some_and(|c| self.is_at_or_below(r, c))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    /// Low on this many polls in a row.
    Low(u32),
    /// Told to turn off this many times, still waiting to see it gone.
    Asked(u32),
    /// Went off after we asked. If it comes back, someone switched it on:
    /// it stays on for the rest of this sleep.
    Off,
    /// Stayed on through `MAX_ATTEMPTS` requests.
    GaveUp,
}

/// What one poll decided.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Decisions {
    /// Serials to turn off now.
    pub power_off: Vec<String>,
    /// Serials that went off since we asked (for the log).
    pub went_off: Vec<String>,
    /// Serials that stayed on however often we asked (for the log).
    pub gave_up: Vec<String>,
}

/// The devices of one sleep. `reset()` when sleep ends or nothing may be
/// turned off (`threshold_now` is `None`); `poll()` with each reading and the
/// threshold of the moment while something may.
#[derive(Default)]
pub struct Watch {
    seen: HashMap<String, Seen>,
}

impl Watch {
    pub fn reset(&mut self) {
        self.seen.clear();
    }

    pub fn poll(&mut self, cfg: &DevicePowerConfig, threshold: u8, devices: &[Reading]) -> Decisions {
        let mut out = Decisions::default();
        for r in devices.iter().filter(|r| !r.serial.is_empty()) {
            let next = match self.seen.get(&r.serial).copied() {
                Some(Seen::Off) => Some(Seen::Off),
                Some(Seen::GaveUp) => Some(Seen::GaveUp),
                Some(Seen::Asked(_)) if !r.connected => {
                    out.went_off.push(r.serial.clone());
                    Some(Seen::Off)
                }
                Some(Seen::Asked(n)) if n >= MAX_ATTEMPTS => {
                    out.gave_up.push(r.serial.clone());
                    Some(Seen::GaveUp)
                }
                Some(Seen::Asked(n)) => {
                    out.power_off.push(r.serial.clone());
                    Some(Seen::Asked(n + 1))
                }
                low => {
                    let streak = match low {
                        Some(Seen::Low(n)) => n,
                        _ => 0,
                    };
                    if !cfg.is_at_or_below(r, threshold) {
                        None
                    } else if streak + 1 >= CONFIRM_POLLS {
                        out.power_off.push(r.serial.clone());
                        Some(Seen::Asked(1))
                    } else {
                        Some(Seen::Low(streak + 1))
                    }
                }
            };
            match next {
                Some(s) => self.seen.insert(r.serial.clone(), s),
                None => self.seen.remove(&r.serial),
            };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On, with one threshold of 15 % (no separate critical one) after 2 hours.
    fn cfg() -> DevicePowerConfig {
        DevicePowerConfig {
            enabled: true,
            battery_percent: 15,
            critical_percent: 0,
            min_sleep_minutes: 120,
            ..Default::default()
        }
    }

    fn dev(serial: &str, kind: DeviceKind, percent: u8) -> Reading {
        Reading {
            serial: serial.into(),
            kind: Some(kind),
            connected: true,
            can_power_off: true,
            battery_percent: Some(percent),
            charging: false,
        }
    }

    #[test]
    fn defaults_are_off_low_30_critical_15_after_an_hour_holding_the_pose() {
        let c = DevicePowerConfig::default();
        assert!(!c.enabled);
        assert!(c.controllers && c.trackers && c.hold_pose);
        assert_eq!(c.threshold_percent(), 30);
        assert_eq!(c.critical_threshold(), Some(15));
        assert_eq!(c.min_sleep(), Duration::from_secs(60 * 60));
        // An old config file without the section loads with these.
        let loaded: crate::Config = serde_json::from_str("{}").unwrap();
        assert!(loaded.device_power == c);
    }

    #[test]
    fn the_threshold_is_critical_before_the_delay_and_low_after_it() {
        let c = DevicePowerConfig { enabled: true, ..Default::default() };
        let hour = Duration::from_secs(3600);
        assert_eq!(c.threshold_now(SleepPhase::Sleep, None), None);
        assert_eq!(c.threshold_now(SleepPhase::Sleep, Some(Duration::ZERO)), Some(15));
        assert_eq!(c.threshold_now(SleepPhase::Sleep, Some(hour - Duration::from_secs(1))), Some(15));
        assert_eq!(c.threshold_now(SleepPhase::Sleep, Some(hour)), Some(30));
        assert_eq!(c.threshold_now(SleepPhase::Prepare, Some(hour * 2)), None, "preparing is not asleep");
        assert_eq!(c.threshold_now(SleepPhase::Awake, Some(hour * 2)), None);
        let off = DevicePowerConfig { enabled: false, ..c.clone() };
        assert_eq!(off.threshold_now(SleepPhase::Sleep, Some(hour * 2)), None);
        // Without a critical threshold nothing happens before the delay.
        let no_critical = DevicePowerConfig { critical_percent: 0, ..c.clone() };
        assert_eq!(no_critical.threshold_now(SleepPhase::Sleep, Some(Duration::ZERO)), None);
        assert_eq!(no_critical.threshold_now(SleepPhase::Sleep, Some(hour)), Some(30));
        // Without a delay the low threshold counts at once.
        let at_once = DevicePowerConfig { min_sleep_minutes: 0, ..c.clone() };
        assert_eq!(at_once.threshold_now(SleepPhase::Sleep, Some(Duration::ZERO)), Some(30));
        // A critical threshold above the low one is the low one.
        let swapped = DevicePowerConfig { battery_percent: 10, critical_percent: 40, ..c };
        assert_eq!(swapped.critical_threshold(), Some(10));
    }

    #[test]
    fn a_critical_device_goes_before_the_delay_and_a_low_one_after_it() {
        let c = DevicePowerConfig { enabled: true, ..Default::default() };
        let mut w = Watch::default();
        let devices = [dev("LOW", DeviceKind::Tracker, 25), dev("CRIT", DeviceKind::Tracker, 12)];
        assert!(c.is_low(&devices[0]) && !c.is_critical(&devices[0]));
        assert!(c.is_low(&devices[1]) && c.is_critical(&devices[1]));
        // Before the delay: the critical threshold.
        let before = c.threshold_now(SleepPhase::Sleep, Some(Duration::from_secs(60))).unwrap();
        assert_eq!(w.poll(&c, before, &devices), Decisions::default());
        assert_eq!(w.poll(&c, before, &devices).power_off, vec!["CRIT".to_string()]);
        let devices = [devices[0].clone(), Reading { connected: false, ..devices[1].clone() }];
        assert_eq!(w.poll(&c, before, &devices).went_off, vec!["CRIT".to_string()]);
        assert_eq!(w.poll(&c, before, &devices), Decisions::default(), "the low one stays on");
        // After it: the low threshold.
        let after = c.threshold_now(SleepPhase::Sleep, Some(Duration::from_secs(3600))).unwrap();
        assert_eq!(w.poll(&c, after, &devices), Decisions::default());
        assert_eq!(w.poll(&c, after, &devices).power_off, vec!["LOW".to_string()]);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let c = DevicePowerConfig { battery_percent: 100, critical_percent: 200, min_sleep_minutes: 100_000, ..cfg() };
        assert_eq!(c.threshold_percent(), 50);
        assert_eq!(c.critical_threshold(), Some(50));
        assert_eq!(c.min_sleep(), Duration::from_secs(720 * 60));
        assert_eq!(DevicePowerConfig { battery_percent: 0, ..cfg() }.threshold_percent(), 1);
    }

    #[test]
    fn low_means_wanted_kind_connected_on_battery_at_or_below_the_threshold() {
        let c = cfg();
        assert!(c.is_low(&dev("a", DeviceKind::Tracker, 15)));
        assert!(c.is_low(&dev("a", DeviceKind::Controller, 3)));
        assert!(!c.is_low(&dev("a", DeviceKind::Tracker, 16)));
        assert!(!c.is_low(&Reading { charging: true, ..dev("a", DeviceKind::Tracker, 5) }));
        assert!(!c.is_low(&Reading { connected: false, ..dev("a", DeviceKind::Tracker, 5) }));
        assert!(!c.is_low(&Reading { can_power_off: false, ..dev("a", DeviceKind::Tracker, 5) }));
        assert!(!c.is_low(&Reading { battery_percent: None, ..dev("a", DeviceKind::Tracker, 5) }));
        assert!(!c.is_low(&Reading { kind: None, ..dev("hmd", DeviceKind::Tracker, 5) }), "not a headset");
        let no_trackers = DevicePowerConfig { trackers: false, ..cfg() };
        assert!(!no_trackers.is_low(&dev("a", DeviceKind::Tracker, 5)));
        assert!(no_trackers.is_low(&dev("a", DeviceKind::Controller, 5)));
        let no_controllers = DevicePowerConfig { controllers: false, ..cfg() };
        assert!(!no_controllers.is_low(&dev("a", DeviceKind::Controller, 5)));
    }

    #[test]
    fn kinds_and_percent_from_libmonado_values() {
        assert_eq!(DeviceKind::from_monado(1, false), None, "headset");
        assert_eq!(DeviceKind::from_monado(2, true), Some(DeviceKind::Controller));
        assert_eq!(DeviceKind::from_monado(3, true), Some(DeviceKind::Controller));
        assert_eq!(DeviceKind::from_monado(4, true), Some(DeviceKind::Controller));
        assert_eq!(DeviceKind::from_monado(5, false), None, "gamepad");
        assert_eq!(DeviceKind::from_monado(6, true), Some(DeviceKind::Tracker));
        assert_eq!(DeviceKind::from_monado(7, false), None);
        assert_eq!(DeviceKind::from_monado(0, true), Some(DeviceKind::Tracker), "a tracker without a type");
        assert_eq!(DeviceKind::from_monado(0, false), None, "unknown and can't be turned off");
        assert_eq!(charge_to_percent(0.149), Some(15));
        assert_eq!(charge_to_percent(1.7), Some(100));
        assert_eq!(charge_to_percent(-1.0), Some(0));
        assert_eq!(charge_to_percent(f32::NAN), None);
    }

    #[test]
    fn a_low_device_is_turned_off_on_the_second_low_poll_and_then_left() {
        let c = cfg();
        let mut w = Watch::default();
        let low = [dev("T1", DeviceKind::Tracker, 10), dev("C1", DeviceKind::Controller, 80)];
        assert_eq!(w.poll(&c, 15, &low), Decisions::default(), "one reading is not enough");
        assert_eq!(w.poll(&c, 15, &low).power_off, vec!["T1".to_string()]);
        // It went off: noted once, never asked again.
        let off = [Reading { connected: false, ..low[0].clone() }, low[1].clone()];
        let d = w.poll(&c, 15, &off);
        assert_eq!(d.went_off, vec!["T1".to_string()]);
        assert!(d.power_off.is_empty());
        assert_eq!(w.poll(&c, 15, &off), Decisions::default());
        // Switched on again by hand during the night: it stays on.
        assert_eq!(w.poll(&c, 15, &low), Decisions::default());
        assert_eq!(w.poll(&c, 15, &low), Decisions::default());
        // The next sleep starts over.
        w.reset();
        assert_eq!(w.poll(&c, 15, &low), Decisions::default());
        assert_eq!(w.poll(&c, 15, &low).power_off, vec!["T1".to_string()]);
    }

    #[test]
    fn a_reading_that_recovers_starts_the_count_again() {
        let c = cfg();
        let mut w = Watch::default();
        assert!(w.poll(&c, 15, &[dev("T1", DeviceKind::Tracker, 10)]).power_off.is_empty());
        assert!(w.poll(&c, 15, &[dev("T1", DeviceKind::Tracker, 60)]).power_off.is_empty());
        assert!(w.poll(&c, 15, &[dev("T1", DeviceKind::Tracker, 10)]).power_off.is_empty());
        assert_eq!(w.poll(&c, 15, &[dev("T1", DeviceKind::Tracker, 10)]).power_off, vec!["T1".to_string()]);
    }

    #[test]
    fn a_device_that_stays_on_is_asked_three_times_then_given_up() {
        let c = cfg();
        let mut w = Watch::default();
        let low = [dev("T1", DeviceKind::Tracker, 10)];
        assert!(w.poll(&c, 15, &low).power_off.is_empty());
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(w.poll(&c, 15, &low).power_off, vec!["T1".to_string()]);
        }
        let d = w.poll(&c, 15, &low);
        assert!(d.power_off.is_empty());
        assert_eq!(d.gave_up, vec!["T1".to_string()]);
        assert_eq!(w.poll(&c, 15, &low), Decisions::default());
    }

    #[test]
    fn devices_without_a_serial_are_ignored() {
        let c = cfg();
        let mut w = Watch::default();
        let nameless = [dev("", DeviceKind::Tracker, 1)];
        assert_eq!(w.poll(&c, 15, &nameless), Decisions::default());
        assert_eq!(w.poll(&c, 15, &nameless), Decisions::default());
    }
}
