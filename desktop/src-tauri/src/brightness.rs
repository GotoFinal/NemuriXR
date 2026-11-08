// Headset brightness (and fan) control with timed fades.
//
//  - Bigscreen Beyond: raw HID feature reports over /dev/hidraw (ported from
//    bsb-control). Works without VR; supports fan speed. Brightness uses
//    OyasumiVR's Beyond scale and safety limits (see `Limits`, `beyond`).
//  - Fallback: libmonado's generic display brightness (any Monado headset; needs
//    monado-service; no fan control).
//
// A `Session` opens the backend once so a fade can write many steps cheaply, and
// `transition()` (run on a thread) lerps from the current level to the target
// over `duration_secs`, cancelable when a newer transition bumps `fade_gen`. A
// fade can carry the phase's color temperature too (`Fade::cct`), and skips any
// channel the user has taken over from the quick controls (`Fade::manual`).
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libmonado::{DeviceLogic, DeviceRole, Monado};
use nemurixr_core::config::BeyondSafetyConfig;

use crate::display_gain::DisplayGain;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Beyond,
    Monado,
    None,
}

/// Pick the best available backend right now (Beyond preferred).
pub fn detect() -> Backend {
    if beyond::present() {
        Backend::Beyond
    } else if monado_available() {
        Backend::Monado
    } else {
        Backend::None
    }
}

pub fn name(b: Backend) -> Option<String> {
    match b {
        Backend::Beyond => Some("Bigscreen Beyond".to_string()),
        Backend::Monado => Some("libmonado".to_string()),
        Backend::None => None,
    }
}

/// Whether a Bigscreen Beyond is connected and whether we can talk to its HID:
/// "absent" (none found), "needs_rule" (found but not writable — udev rule
/// missing), or "ready" (found and writable).
pub fn beyond_status() -> &'static str {
    use std::fs::OpenOptions;
    match beyond::find_device() {
        None => "absent",
        Some(path) => {
            if OpenOptions::new().read(true).write(true).open(&path).is_ok() {
                "ready"
            } else {
                "needs_rule"
            }
        }
    }
}

/// Is a Bigscreen Beyond plugged in (whether or not we may write to it)?
pub fn beyond_present() -> bool {
    beyond::present()
}

// --- limits (OyasumiVR's Beyond safety rules) ----------------------------------

/// Beyond brightness: the darkest setting (OyasumiVR's `softwareStops[0]`).
pub const BEYOND_MIN_BRIGHTNESS: u8 = 10;
/// Above this the Beyond is in overdrive (OyasumiVR `overdriveThreshold`).
pub const BEYOND_OVERDRIVE: u8 = 100;
/// Above this the manufacturer no longer supports it (OyasumiVR `riskThreshold`).
pub const BEYOND_RISK: u8 = 150;
/// The hardware maximum (OyasumiVR's last hardware stop, raw 1023).
pub const BEYOND_MAX_BRIGHTNESS: u8 = 237;
/// The lowest fan speed Bigscreen supports (OyasumiVR `MIN_SAFE_FAN_SPEED`).
pub const BEYOND_MIN_SAFE_FAN: u8 = 40;

/// The ranges brightness/fan may be set within on the current backend, and
/// the overdrive fan rule. Every write goes through these.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    pub brightness_min: u8,
    pub brightness_max: u8,
    pub fan_min: u8,
    /// Fan control exists (Bigscreen Beyond).
    pub fan: bool,
    /// Hold the fan at 100 % while brightness is above 100 %.
    pub overdrive_fan_safety: bool,
}

impl Limits {
    pub fn new(backend: Backend, safety: &BeyondSafetyConfig) -> Self {
        match backend {
            Backend::Beyond => {
                let ceiling = if safety.limit_brightness { BEYOND_RISK } else { BEYOND_MAX_BRIGHTNESS };
                Limits {
                    brightness_min: BEYOND_MIN_BRIGHTNESS,
                    brightness_max: safety.max_brightness.clamp(BEYOND_OVERDRIVE, ceiling),
                    fan_min: if safety.limit_fan_speed { BEYOND_MIN_SAFE_FAN } else { 0 },
                    fan: true,
                    overdrive_fan_safety: safety.overdrive_fan_safety,
                }
            }
            // libmonado: plain 0–100 % (written as 0..1), no fan.
            Backend::Monado | Backend::None => {
                Limits { brightness_min: 0, brightness_max: 100, fan_min: 0, fan: false, overdrive_fan_safety: false }
            }
        }
    }

    pub fn brightness(&self, pct: u8) -> u8 {
        pct.clamp(self.brightness_min, self.brightness_max)
    }

    pub fn fan(&self, pct: u8) -> u8 {
        pct.clamp(self.fan_min, 100)
    }

    /// Overdrive fan safety holds the fan at 100 % at this brightness.
    pub fn fan_forced(&self, brightness: u8) -> bool {
        self.fan && self.overdrive_fan_safety && self.brightness(brightness) > BEYOND_OVERDRIVE
    }

    /// The fan speed actually written for a requested (brightness, fan).
    pub fn effective_fan(&self, brightness: u8, fan: u8) -> u8 {
        if self.fan_forced(brightness) {
            100
        } else {
            self.fan(fan)
        }
    }

    /// Validate a brightness from the quick controls (no silent clamping).
    pub fn check_brightness(&self, pct: u8) -> Result<u8, String> {
        if (self.brightness_min..=self.brightness_max).contains(&pct) {
            Ok(pct)
        } else {
            Err(format!("brightness must be {}–{} %", self.brightness_min, self.brightness_max))
        }
    }

    /// Validate a fan speed from the quick controls.
    pub fn check_fan(&self, pct: u8) -> Result<u8, String> {
        if !self.fan {
            Err("fan control needs a Bigscreen Beyond".into())
        } else if (self.fan_min..=100).contains(&pct) {
            Ok(pct)
        } else {
            Err(format!("fan speed must be {}–100 %", self.fan_min))
        }
    }
}

// --- sessions -----------------------------------------------------------------

/// An open handle to the backend, reused across the steps of a fade.
pub enum Session {
    Beyond(PathBuf),
    Monado(Monado),
    None,
}

impl Session {
    pub fn open(backend: Backend) -> Self {
        match backend {
            Backend::Beyond => beyond::find_device().map(Session::Beyond).unwrap_or(Session::None),
            Backend::Monado => Monado::auto_connect().ok().map(Session::Monado).unwrap_or(Session::None),
            Backend::None => Session::None,
        }
    }

    /// Write a brightness (already within the backend's limits).
    fn write_brightness(&self, pct: u8) {
        match self {
            Session::Beyond(path) => {
                if !beyond::write_brightness(path, beyond::percent_to_raw(pct)) {
                    log::warn!("Beyond HID write failed (brightness)");
                }
            }
            Session::Monado(m) => {
                if let Ok(dev) = m.device_from_role(DeviceRole::Head) {
                    let _ = dev.set_brightness((pct.min(100) as f32 / 100.0).clamp(0.0, 1.0), false);
                }
            }
            Session::None => {}
        }
    }

    /// Write a fan speed (already within the limits). Beyond only.
    fn write_fan(&self, pct: u8) {
        if let Session::Beyond(path) = self {
            if !beyond::write_fan(path, pct.min(100)) {
                log::warn!("Beyond HID write failed (fan)");
            }
        }
    }
}

/// Move the headset from the requested level `prev` (None = unknown) to the
/// requested level `next`, both as (brightness %, fan %). Brightness is written
/// when it changed (or `force_b`); the fan whenever the speed actually written —
/// after the minimum and the overdrive rule — changed (or `force_f`). Returns
/// `next` clamped to the limits, which is what the caller should record.
pub fn write_levels(session: &Session, limits: &Limits, prev: Option<(u8, u8)>, next: (u8, u8), force_b: bool, force_f: bool) -> (u8, u8) {
    // `prev` is what was recorded (already within the limits of its time):
    // compare against it as is, so tightened limits still get written.
    let next = (limits.brightness(next.0), limits.fan(next.1));
    if force_b || prev.map(|p| p.0) != Some(next.0) {
        session.write_brightness(next.0);
    }
    if limits.fan {
        let eff = limits.effective_fan(next.0, next.1);
        if force_f || prev.map(|(b, f)| limits.effective_fan(b, f)) != Some(eff) {
            session.write_fan(eff);
        }
    }
    next
}

/// Set a level immediately (no fade) — used for previews and instant snaps.
pub fn set_now(backend: Backend, limits: &Limits, brightness_pct: u8, fan_pct: u8) -> (u8, u8) {
    write_levels(&Session::open(backend), limits, None, (brightness_pct, fan_pct), true, true)
}

// --- fades -----------------------------------------------------------------------

/// Quick-control channels the user took over during the current phase. A fade
/// leaves those channels alone until the next phase change resets the mask.
pub const MANUAL_BRIGHTNESS: u8 = 1;
pub const MANUAL_FAN: u8 = 2;
pub const MANUAL_CCT: u8 = 4;

/// What a transition needs besides the brightness/fan target.
pub struct Fade {
    pub limits: Limits,
    /// `MANUAL_*` bits set by the quick controls since this phase began.
    pub manual: Arc<AtomicU8>,
    /// Color temperature: the applier and this phase's target (Kelvin).
    pub cct: Option<(Arc<DisplayGain>, u32)>,
}

/// Fade from the current level (in `current`) to `to` over `duration_secs`,
/// updating `current` as it goes. Aborts if `fade_gen` no longer equals `gen`
/// (a newer transition superseded this one). Intended to be run on a thread.
#[allow(clippy::too_many_arguments)]
pub fn transition(
    backend: Backend,
    current: Arc<Mutex<Option<(u8, u8)>>>,
    fade_gen: Arc<AtomicU64>,
    gen: u64,
    to: (u8, u8),
    duration_secs: u32,
    fade: Fade,
) {
    let session = Session::open(backend);
    let limits = fade.limits;
    let to = (limits.brightness(to.0), limits.fan(to.1));
    let from = current.lock().unwrap().map(|(b, f)| (limits.brightness(b), limits.fan(f))).unwrap_or(to);
    let cct_from = fade.cct.as_ref().map(|(gain, _)| gain.desired());
    let cct_done = match (&fade.cct, cct_from) {
        (Some((_, target)), Some(from)) => from == *target,
        _ => true,
    };
    if duration_secs == 0 || (from == to && cct_done) {
        step(&session, &limits, &current, &fade, to, fade.cct.as_ref().map(|c| c.1), true);
        return;
    }
    let start = Instant::now();
    let total = duration_secs as f32;
    let mut first = true;
    loop {
        if fade_gen.load(Ordering::SeqCst) != gen {
            return; // superseded by a newer transition
        }
        let t = (start.elapsed().as_secs_f32() / total).min(1.0);
        let level = (lerp(from.0, to.0, t), lerp(from.1, to.1, t));
        let cct = match (&fade.cct, cct_from) {
            (Some((_, target)), Some(from)) => Some(lerp_u32(from, *target, t)),
            _ => None,
        };
        step(&session, &limits, &current, &fade, level, cct, first);
        first = false;
        if t >= 1.0 {
            break;
        }
        // Everything taken over by hand? Nothing left to fade.
        let all = MANUAL_BRIGHTNESS | MANUAL_FAN | if fade.cct.is_some() { MANUAL_CCT } else { 0 };
        if fade.manual.load(Ordering::SeqCst) & all == all {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One fade step: write the channels the user hasn't taken over.
fn step(session: &Session, limits: &Limits, current: &Mutex<Option<(u8, u8)>>, fade: &Fade, level: (u8, u8), cct: Option<u32>, force: bool) {
    let manual = fade.manual.load(Ordering::SeqCst);
    {
        let mut cur = current.lock().unwrap();
        let prev = *cur;
        let keep = prev.unwrap_or(level);
        let next = (
            if manual & MANUAL_BRIGHTNESS != 0 { keep.0 } else { level.0 },
            if manual & MANUAL_FAN != 0 { keep.1 } else { level.1 },
        );
        // The first step rewrites the channels the fade owns even if unchanged.
        let written = write_levels(session, limits, prev, next, force && manual & MANUAL_BRIGHTNESS == 0, force && manual & MANUAL_FAN == 0);
        *cur = Some(written);
    }
    if let (Some((gain, _)), Some(k)) = (&fade.cct, cct) {
        if manual & MANUAL_CCT == 0 {
            gain.set(k);
        }
    }
}

fn lerp(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

fn lerp_u32(a: u32, b: u32, t: f32) -> u32 {
    (a as f64 + (b as f64 - a as f64) * t as f64).round().max(0.0) as u32
}

fn monado_available() -> bool {
    let Ok(m) = Monado::auto_connect() else { return false };
    let Ok(dev) = m.device_from_role(DeviceRole::Head) else { return false };
    dev.brightness().is_ok()
}

/// Bigscreen Beyond HID control (VID 0x35BD / PID 0x0101).
mod beyond {
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;
    use std::path::{Path, PathBuf};

    const VID: &str = "000035BD"; // as it appears in HID_ID (8 hex)
    const PID: &str = "00000101";
    const CMD_BRIGHTNESS: u8 = 0x49; // [0x49, hi, lo] — u16 BE, 0..=1023
    const CMD_FAN: u8 = 0x46; // [0x46, speed] — u8, 0..=100
    const REPORT_LEN: usize = 65;

    /// OyasumiVR's Beyond curve (bigscreen-beyond-hardware-brightness-control-
    /// driver.ts): the shown percent maps piecewise-linearly onto the hardware
    /// percent through the stops 10 → -23, 100 → 100, 237 → 237, and the
    /// hardware percent onto the raw 0..=1023 value with one line up to 100 %
    /// (official range) and a steeper one above (overdrive).
    pub fn percent_to_raw(pct: u8) -> u16 {
        const SW: [f64; 3] = [10.0, 100.0, 237.0];
        const HW: [f64; 3] = [-23.0, 100.0, 237.0];
        let p = (pct as f64).clamp(SW[0], SW[2]);
        let i = if p <= SW[1] { 0 } else { 1 };
        let hw = HW[i] + (HW[i + 1] - HW[i]) * (p - SW[i]) / (SW[i + 1] - SW[i]);
        let hw = hw.clamp(-23.0, 237.0);
        let raw = if hw <= 100.0 { 2.1621 * hw + 49.845 } else { 5.5259 * hw - 286.7 };
        raw.round().clamp(0.0, 1023.0) as u16
    }

    // HIDIOCSFEATURE(len) = _IOC(_IOC_WRITE|_IOC_READ, 'H'=0x48, 0x06, len)
    fn hidiocsfeature(len: usize) -> libc::c_ulong {
        ((3u64 << 30) | ((len as u64) << 16) | (0x48u64 << 8) | 0x06) as libc::c_ulong
    }

    pub fn find_device() -> Option<PathBuf> {
        for entry in std::fs::read_dir("/sys/class/hidraw").ok()?.flatten() {
            let uevent = entry.path().join("device/uevent");
            let Ok(txt) = std::fs::read_to_string(&uevent) else { continue };
            let matches = txt
                .lines()
                .any(|l| l.starts_with("HID_ID=") && l.contains(VID) && l.contains(PID));
            if matches {
                return Some(PathBuf::from("/dev").join(entry.file_name()));
            }
        }
        None
    }

    pub fn present() -> bool {
        find_device().is_some()
    }

    fn send_feature(fd: i32, payload: &[u8]) -> bool {
        let mut buf = [0u8; REPORT_LEN];
        for (i, b) in payload.iter().enumerate() {
            if i + 1 < REPORT_LEN {
                buf[i + 1] = *b;
            }
        }
        let r = unsafe { libc::ioctl(fd, hidiocsfeature(REPORT_LEN), buf.as_ptr()) };
        r >= 0
    }

    fn send(path: &Path, payload: &[u8]) -> bool {
        let Ok(file) = OpenOptions::new().read(true).write(true).open(path) else { return false };
        send_feature(file.as_raw_fd(), payload)
    }

    pub fn write_brightness(path: &Path, raw: u16) -> bool {
        let raw = raw.min(1023);
        send(path, &[CMD_BRIGHTNESS, (raw >> 8) as u8, (raw & 0xFF) as u8])
    }

    pub fn write_fan(path: &Path, fan_pct: u8) -> bool {
        send(path, &[CMD_FAN, fan_pct.min(100)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beyond_curve_matches_oyasumivr() {
        // OyasumiVR's stops: 10 % is the darkest (raw 0), 100 % the official
        // maximum, 150 % its risk threshold, 237 % the hardware maximum.
        assert_eq!(beyond::percent_to_raw(10), 0);
        assert_eq!(beyond::percent_to_raw(100), 266);
        assert_eq!(beyond::percent_to_raw(150), 542);
        assert_eq!(beyond::percent_to_raw(237), 1023);
        // Out of range clamps to the ends.
        assert_eq!(beyond::percent_to_raw(0), 0);
        assert_eq!(beyond::percent_to_raw(255), 1023);
        // Monotonic over the whole range.
        let raws: Vec<u16> = (10..=237).map(beyond::percent_to_raw).collect();
        assert!(raws.windows(2).all(|w| w[0] < w[1]), "{raws:?}");
    }

    fn safety() -> BeyondSafetyConfig {
        BeyondSafetyConfig::default()
    }

    #[test]
    fn beyond_limits_follow_oyasumivr() {
        let l = Limits::new(Backend::Beyond, &safety());
        assert_eq!((l.brightness_min, l.brightness_max, l.fan_min), (10, 150, 40));
        assert_eq!(l.brightness(5), 10);
        assert_eq!(l.brightness(200), 150);
        assert_eq!(l.fan(20), 40);
        // Overdrive fan safety: above 100 % brightness the fan runs at 100 %.
        assert!(!l.fan_forced(100) && l.fan_forced(101));
        assert_eq!(l.effective_fan(100, 50), 50);
        assert_eq!(l.effective_fan(120, 50), 100);

        // The user's limit sits within 100..=150, or ..=237 with the safe range off.
        let mut s = safety();
        s.max_brightness = 237;
        assert_eq!(Limits::new(Backend::Beyond, &s).brightness_max, 150);
        s.limit_brightness = false;
        assert_eq!(Limits::new(Backend::Beyond, &s).brightness_max, 237);
        s.max_brightness = 50;
        assert_eq!(Limits::new(Backend::Beyond, &s).brightness_max, 100);
        s.limit_fan_speed = false;
        s.overdrive_fan_safety = false;
        let l = Limits::new(Backend::Beyond, &s);
        assert_eq!(l.fan_min, 0);
        assert!(!l.fan_forced(100) && l.effective_fan(100, 0) == 0);

        // libmonado: 0–100 %, no fan.
        let m = Limits::new(Backend::Monado, &safety());
        assert_eq!((m.brightness_min, m.brightness_max, m.fan), (0, 100, false));
        assert!(!m.fan_forced(100));
    }

    #[test]
    fn quick_values_are_validated_not_clamped() {
        let l = Limits::new(Backend::Beyond, &safety());
        assert_eq!(l.check_brightness(10), Ok(10));
        assert_eq!(l.check_brightness(150), Ok(150));
        assert!(l.check_brightness(9).is_err());
        assert!(l.check_brightness(151).is_err());
        assert_eq!(l.check_fan(40), Ok(40));
        assert_eq!(l.check_fan(100), Ok(100));
        assert!(l.check_fan(39).is_err());
        assert!(l.check_fan(101).is_err());
        let m = Limits::new(Backend::Monado, &safety());
        assert!(m.check_fan(50).is_err(), "no fan without a Beyond");
        assert_eq!(m.check_brightness(0), Ok(0));
        assert!(m.check_brightness(101).is_err());
        let none = Limits::new(Backend::None, &safety());
        assert!(none.check_fan(50).is_err());
    }

    #[test]
    fn write_levels_records_clamped_values() {
        let l = Limits::new(Backend::Beyond, &safety());
        // Session::None writes nothing; the recorded values are clamped.
        assert_eq!(write_levels(&Session::None, &l, None, (5, 10), true, true), (10, 40));
        assert_eq!(write_levels(&Session::None, &l, Some((100, 50)), (200, 50), false, false), (150, 50));
    }

    fn fade(manual: u8, cct: Option<(Arc<DisplayGain>, u32)>) -> Fade {
        Fade { limits: Limits::new(Backend::Beyond, &safety()), manual: Arc::new(AtomicU8::new(manual)), cct }
    }

    #[test]
    fn a_fade_carries_cct_and_leaves_manual_channels_alone() {
        // Brightness was taken over by hand: the fade only moves fan + CCT.
        let current = Arc::new(Mutex::new(Some((120, 100))));
        let gain = Arc::new(DisplayGain::new(6600));
        let gen = Arc::new(AtomicU64::new(1));
        transition(Backend::None, current.clone(), gen.clone(), 1, (10, 40), 1, fade(MANUAL_BRIGHTNESS, Some((gain.clone(), 2700))));
        assert_eq!(*current.lock().unwrap(), Some((120, 40)));
        assert_eq!(gain.desired(), 2700);

        // An instant change with the color temperature taken over leaves it be.
        let gain = Arc::new(DisplayGain::new(3000));
        transition(Backend::None, current.clone(), gen.clone(), 1, (50, 60), 0, fade(MANUAL_CCT, Some((gain.clone(), 2000))));
        assert_eq!(*current.lock().unwrap(), Some((50, 60)));
        assert_eq!(gain.desired(), 3000);

        // A superseded fade does nothing.
        transition(Backend::None, current.clone(), gen, 7, (10, 40), 5, fade(0, Some((gain.clone(), 2000))));
        assert_eq!(*current.lock().unwrap(), Some((50, 60)));
        assert_eq!(gain.desired(), 3000);
    }

    #[test]
    fn lerps_round_and_reach_the_end() {
        assert_eq!(lerp(10, 100, 0.0), 10);
        assert_eq!(lerp(10, 100, 0.5), 55);
        assert_eq!(lerp(100, 10, 1.0), 10);
        assert_eq!(lerp_u32(6600, 2000, 0.0), 6600);
        assert_eq!(lerp_u32(6600, 2000, 0.5), 4300);
        assert_eq!(lerp_u32(6600, 2000, 1.0), 2000);
    }
}
