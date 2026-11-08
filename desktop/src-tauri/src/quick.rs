// Quick controls: brightness, fan speed and display color temperature, set
// live from the desktop Home card and the overlay's Headset page (OyasumiVR's
// quick brightness / fan / CCT modals).
//
//  - Validation: values must lie within `State::quick`'s ranges (OyasumiVR's
//    Beyond limits, see `brightness::Limits`); anything else is refused, from
//    the desktop UI and the overlay alike.
//  - Debouncing: sets are coalesced and applied by one worker thread at most
//    every `APPLY_INTERVAL` (50 ms); the last value always lands.
//  - Fades: a manual change wins over a running sleep-phase fade for that
//    channel until the next phase change. The fade keeps fading the channels
//    you didn't touch (`brightness::MANUAL_*`); the next transition (or a
//    preview) starts from what you set.
//  - Color temperature is persisted in the config (written once it has been
//    still for a second), and re-applied whenever Monado (re)connects and
//    when the Beyond is plugged in (`spawn_monitor`). Like brightness, it is
//    left as it is when NemuriXR quits.
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use nemurixr_core::color_temperature::{clamp_kelvin, MAX_KELVIN, MIN_KELVIN};
use nemurixr_core::ipc::QuickSet;
use nemurixr_core::state::{ColorTempStatus, QuickState};
use nemurixr_core::SleepPhase;

use crate::brightness::{self, Backend, Limits, Session, MANUAL_BRIGHTNESS, MANUAL_CCT, MANUAL_FAN};
use crate::display_gain::DisplayGain;
use crate::{Engine, Shared};

/// At most one write per channel per this long while a slider moves.
pub const APPLY_INTERVAL: Duration = Duration::from_millis(50);
/// How often the monitor checks Monado's connection and the Beyond's plug.
const MONITOR_POLL: Duration = Duration::from_secs(2);
/// The color temperature is saved once it has been still this long.
const PERSIST_QUIET: Duration = Duration::from_secs(1);
/// A cached brightness session older than this is reopened (Monado restarts,
/// the Beyond re-enumerates).
const SESSION_TTL: Duration = Duration::from_secs(2);

/// Values that can be folded together while they wait to be applied.
pub trait Coalesce {
    fn coalesce(&mut self, newer: Self);
}

impl Coalesce for QuickSet {
    fn coalesce(&mut self, newer: Self) {
        self.merge(newer);
    }
}

/// Throttles a stream of updates: the first goes through at once, later ones
/// at most every `interval`, coalesced, and the last one is never dropped.
pub struct Throttle<T> {
    interval: Duration,
    last: Option<Instant>,
    pending: Option<T>,
}

impl<T: Coalesce> Throttle<T> {
    pub fn new(interval: Duration) -> Self {
        Self { interval, last: None, pending: None }
    }

    /// Queue `v`, folded into anything still waiting.
    pub fn offer(&mut self, v: T) {
        match &mut self.pending {
            Some(p) => p.coalesce(v),
            None => self.pending = Some(v),
        }
    }

    /// How long until the pending value is due (`None` = nothing pending).
    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.pending.as_ref()?;
        Some(match self.last {
            Some(last) => (last + self.interval).saturating_duration_since(now),
            None => Duration::ZERO,
        })
    }

    /// What's waiting to be applied, if anything.
    pub fn pending(&self) -> Option<&T> {
        self.pending.as_ref()
    }

    /// The pending value if it's due at `now` (and mark it applied).
    pub fn take(&mut self, now: Instant) -> Option<T> {
        if self.due_in(now)? > Duration::ZERO {
            return None;
        }
        self.last = Some(now);
        self.pending.take()
    }
}

/// Check a quick-controls change against the current limits. Out-of-range
/// values are refused (not clamped): neither the UI nor the overlay should
/// ever send them.
pub fn validate(v: &QuickSet, limits: &Limits, backend: Backend, cct: ColorTempStatus) -> Result<(), String> {
    if let Some(b) = v.brightness {
        if backend == Backend::None {
            return Err("no brightness control: no Bigscreen Beyond or libmonado headset found".into());
        }
        limits.check_brightness(b)?;
    }
    if let Some(f) = v.fan {
        limits.check_fan(f)?;
    }
    if let Some(k) = v.color_temperature {
        match cct {
            ColorTempStatus::Unsupported => return Err("color temperature needs the NemuriXR Monado build".into()),
            ColorTempStatus::NoMonado => return Err("color temperature needs Monado".into()),
            ColorTempStatus::Ready | ColorTempStatus::Waiting => {}
        }
        if !(MIN_KELVIN..=MAX_KELVIN).contains(&k) {
            return Err(format!("color temperature must be {MIN_KELVIN}–{MAX_KELVIN} K"));
        }
    }
    Ok(())
}

/// One queued write, with what it needs to land on the right backend.
#[derive(Clone)]
struct Job {
    values: QuickSet,
    backend: Backend,
    limits: Limits,
    /// Assumed level when NemuriXR hasn't set one yet (the phase's).
    seed: (u8, u8),
    current: Arc<Mutex<Option<(u8, u8)>>>,
    /// Rewrite both channels (the limits changed under the current level).
    force: bool,
}

impl Coalesce for Job {
    fn coalesce(&mut self, newer: Self) {
        self.values.merge(newer.values);
        self.backend = newer.backend;
        self.limits = newer.limits;
        self.seed = newer.seed;
        self.current = newer.current;
        self.force |= newer.force;
    }
}

type Queue = Arc<(Mutex<Throttle<Job>>, Condvar)>;

/// The engine's quick-controls state.
pub struct Quick {
    /// The display color temperature applier (libmonado).
    pub gain: Arc<DisplayGain>,
    /// `MANUAL_*` channels taken over since the current phase began.
    pub manual: Arc<AtomicU8>,
    queue: Queue,
    /// The limits the current level was last checked against.
    last_limits: Option<Limits>,
}

impl Quick {
    pub fn new() -> Self {
        let gain = Arc::new(DisplayGain::default());
        let queue: Queue = Arc::new((Mutex::new(Throttle::new(APPLY_INTERVAL)), Condvar::new()));
        {
            let (queue, gain) = (queue.clone(), gain.clone());
            std::thread::Builder::new()
                .name("quick-controls".into())
                .spawn(move || worker(queue, gain))
                .expect("spawn the quick-controls worker");
        }
        Quick { gain, manual: Arc::new(AtomicU8::new(0)), queue, last_limits: None }
    }

    fn push(&self, job: Job) {
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().offer(job);
        cv.notify_one();
    }
}

fn worker(queue: Queue, gain: Arc<DisplayGain>) {
    let mut session: Option<(Backend, Session, Instant)> = None;
    loop {
        let job = {
            let (lock, cv) = &*queue;
            let mut t = lock.lock().unwrap();
            loop {
                let now = Instant::now();
                match t.due_in(now) {
                    None => t = cv.wait(t).unwrap(),
                    Some(d) if d.is_zero() => break t.take(now).expect("due"),
                    Some(d) => t = cv.wait_timeout(t, d).unwrap().0,
                }
            }
        };
        if let Some(k) = job.values.color_temperature {
            gain.set(k);
        }
        let (b, f) = (job.values.brightness, job.values.fan);
        if b.is_none() && f.is_none() && !job.force {
            continue;
        }
        let fresh = matches!(&session, Some((be, _, at)) if *be == job.backend && at.elapsed() < SESSION_TTL);
        if !fresh {
            session = Some((job.backend, Session::open(job.backend), Instant::now()));
        }
        let (_, s, at) = session.as_mut().expect("just opened");
        *at = Instant::now();
        let mut cur = job.current.lock().unwrap();
        let prev = *cur;
        let base = prev.unwrap_or(job.seed);
        let next = (b.unwrap_or(base.0), f.unwrap_or(base.1));
        // Unknown level: assume the untouched channel sits at the seed (so it
        // isn't rewritten) and write the touched one regardless.
        let force_b = job.force || (prev.is_none() && b.is_some());
        let force_f = job.force || (prev.is_none() && f.is_some());
        *cur = Some(brightness::write_levels(s, &job.limits, Some(base), next, force_b, force_f));
    }
}

/// Every couple of seconds: keep the libmonado color-gain connection up
/// (re-applying after Monado restarts), re-apply on Beyond plug-in and follow
/// the brightness backend, and save a settled color temperature.
pub fn spawn_monitor(engine: Shared) {
    let gain = {
        let g = engine.lock().unwrap();
        g.quick.gain.load(g.config.headset.color_temperature);
        g.quick.gain.clone()
    };
    std::thread::Builder::new()
        .name("quick-monitor".into())
        .spawn(move || {
            let mut beyond = brightness::beyond_present();
            loop {
                gain.poll();
                let now = brightness::beyond_present();
                if now != beyond {
                    beyond = now;
                    if now {
                        log::info!("Bigscreen Beyond plugged in; re-applying the color temperature");
                        gain.reapply();
                    }
                    let backend = if now { Backend::Beyond } else { brightness::detect() };
                    let mut g = engine.lock().unwrap();
                    g.brightness = backend;
                    g.state.brightness_backend = brightness::name(backend);
                }
                if gain.settled(PERSIST_QUIET) {
                    let k = gain.desired();
                    let mut g = engine.lock().unwrap();
                    if g.config.headset.color_temperature != k {
                        g.config.headset.color_temperature = k;
                        g.config.save();
                    }
                }
                std::thread::sleep(MONITOR_POLL);
            }
        })
        .expect("spawn the quick-controls monitor");
}

impl Engine {
    pub(crate) fn quick_limits(&self) -> Limits {
        Limits::new(self.brightness, &self.config.headset.beyond)
    }

    /// The level assumed before NemuriXR has set one: the current phase's.
    fn quick_seed(&self, limits: &Limits) -> (u8, u8) {
        let l = self.brightness_level(self.state.sleep_phase);
        (limits.brightness(l.brightness), limits.fan(l.fan))
    }

    /// Apply a quick-controls change (desktop card or overlay), validated.
    pub(crate) fn quick_set(&mut self, values: QuickSet) -> Result<(), String> {
        let limits = self.quick_limits();
        validate(&values, &limits, self.brightness, self.quick.gain.status())?;
        if values.is_empty() {
            return Ok(());
        }
        // This channel is yours until the next phase change.
        let mut bits = 0;
        if values.brightness.is_some() {
            bits |= MANUAL_BRIGHTNESS;
        }
        if values.fan.is_some() {
            bits |= MANUAL_FAN;
        }
        if let Some(k) = values.color_temperature {
            bits |= MANUAL_CCT;
            // Shown at once; written by the worker.
            self.quick.gain.set_desired(k);
        }
        self.quick.manual.fetch_or(bits, Ordering::SeqCst);
        let seed = self.quick_seed(&limits);
        self.quick.push(Job { values, backend: self.brightness, limits, seed, current: self.bright_current.clone(), force: false });
        Ok(())
    }

    /// After a settings change: if the Beyond limits changed, bring the
    /// current level within them (e.g. the fan minimum was turned back on).
    pub(crate) fn quick_enforce_limits(&mut self) {
        let limits = self.quick_limits();
        if self.quick.last_limits == Some(limits) {
            return;
        }
        self.quick.last_limits = Some(limits);
        let Some(cur) = *self.bright_current.lock().unwrap() else { return };
        let values = QuickSet { brightness: Some(limits.brightness(cur.0)), fan: Some(limits.fan(cur.1)), color_temperature: None };
        let seed = self.quick_seed(&limits);
        self.quick.push(Job { values, backend: self.brightness, limits, seed, current: self.bright_current.clone(), force: true });
    }

    /// What a phase transition fades besides brightness/fan: the phase's color
    /// temperature, if it has one. Starting a transition hands every channel
    /// back to the automation.
    pub(crate) fn quick_fade(&self) -> brightness::Fade {
        self.quick.manual.store(0, Ordering::SeqCst);
        let target = self.config.headset.cct_for(self.state.sleep_phase);
        brightness::Fade {
            limits: self.quick_limits(),
            manual: self.quick.manual.clone(),
            cct: target.map(|k| (self.quick.gain.clone(), clamp_kelvin(k))),
        }
    }

    /// The "Preview on headset" button: a phase's color temperature, if set.
    pub(crate) fn preview_color_temperature(&self, phase: SleepPhase) {
        if let Some(k) = self.config.headset.cct_for(phase) {
            self.quick.gain.set(k);
        }
    }

    pub(crate) fn quick_state(&self) -> QuickState {
        let limits = self.quick_limits();
        let cur = *self.bright_current.lock().unwrap();
        let (mut brightness, mut fan) = cur.unwrap_or_else(|| self.quick_seed(&limits));
        // Show what's queued, not what was last written, so a slider that was
        // just let go doesn't jump back for a poll.
        if let Some(job) = self.quick.queue.0.lock().unwrap().pending() {
            brightness = job.values.brightness.unwrap_or(brightness);
            fan = job.values.fan.unwrap_or(fan);
        }
        QuickState {
            brightness,
            fan,
            levels_known: cur.is_some(),
            color_temperature: self.quick.gain.desired(),
            color_temperature_status: self.quick.gain.status(),
            brightness_available: self.brightness != Backend::None,
            brightness_min: limits.brightness_min,
            brightness_max: limits.brightness_max,
            fan_available: limits.fan,
            fan_min: limits.fan_min,
            fan_forced: limits.fan_forced(brightness),
        }
    }
}

/// Set brightness / fan / color temperature from the desktop quick card.
#[tauri::command]
pub fn quick_set(engine: tauri::State<Shared>, values: QuickSet) -> Result<(), String> {
    engine.lock().unwrap().quick_set(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nemurixr_core::config::BeyondSafetyConfig;

    #[derive(Debug, PartialEq)]
    struct V(Vec<u32>);
    impl Coalesce for V {
        fn coalesce(&mut self, newer: Self) {
            self.0.extend(newer.0);
        }
    }

    #[test]
    fn throttle_applies_at_most_every_interval_and_keeps_the_last_value() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut t = Throttle::new(APPLY_INTERVAL);
        assert_eq!(t.due_in(t0), None);
        // The first value goes straight through.
        t.offer(V(vec![1]));
        assert_eq!(t.due_in(t0), Some(Duration::ZERO));
        assert_eq!(t.take(t0), Some(V(vec![1])));
        // Values within the next 50 ms wait, folded together.
        t.offer(V(vec![2]));
        t.offer(V(vec![3]));
        assert_eq!(t.take(ms(20)), None);
        assert_eq!(t.due_in(ms(20)), Some(Duration::from_millis(30)));
        assert_eq!(t.take(ms(50)), Some(V(vec![2, 3])));
        // Nothing pending: nothing due, even long after.
        assert_eq!(t.take(ms(500)), None);
        // A value long after the last apply goes straight through again.
        t.offer(V(vec![4]));
        assert_eq!(t.take(ms(500)), Some(V(vec![4])));
    }

    #[test]
    fn a_drag_is_throttled_to_the_interval_and_ends_on_its_final_value() {
        // A slider dragged with an event every 7 ms for about a second.
        let t0 = Instant::now();
        let mut t = Throttle::new(APPLY_INTERVAL);
        let mut applied = Vec::new();
        let mut end = t0;
        for i in 0..=143u64 {
            end = t0 + Duration::from_millis(i * 7);
            t.offer(QuickSet { brightness: Some((i * 100 / 143) as u8), ..Default::default() });
            if let Some(v) = t.take(end) {
                applied.push((end, v.brightness.unwrap()));
            }
        }
        // …then the worker picks up whatever is left once it's due.
        if let Some(d) = t.due_in(end) {
            let due = end + d;
            applied.push((due, t.take(due).unwrap().brightness.unwrap()));
        }
        assert!(applied.windows(2).all(|w| w[1].0 - w[0].0 >= APPLY_INTERVAL), "{applied:?}");
        assert!(applied.len() <= 22, "{} writes for ~1 s", applied.len());
        assert!(applied.len() >= 15, "{} writes for ~1 s", applied.len());
        assert_eq!(applied.last().unwrap().1, 100, "the final value lands");
        assert!(t.due_in(end + Duration::from_secs(1)).is_none());
    }

    #[test]
    fn throttle_merges_channels() {
        let t0 = Instant::now();
        let mut t = Throttle::new(APPLY_INTERVAL);
        t.offer(QuickSet { brightness: Some(50), ..Default::default() });
        t.take(t0);
        t.offer(QuickSet { fan: Some(60), ..Default::default() });
        t.offer(QuickSet { brightness: Some(70), color_temperature: Some(3000), ..Default::default() });
        let v = t.take(t0 + APPLY_INTERVAL).unwrap();
        assert_eq!(v, QuickSet { brightness: Some(70), fan: Some(60), color_temperature: Some(3000) });
    }

    #[test]
    fn validation_refuses_out_of_range_values() {
        let beyond = Limits::new(Backend::Beyond, &BeyondSafetyConfig::default());
        let ok = |v: QuickSet| validate(&v, &beyond, Backend::Beyond, ColorTempStatus::Ready);
        assert!(ok(QuickSet { brightness: Some(10), fan: Some(40), color_temperature: Some(1000) }).is_ok());
        assert!(ok(QuickSet { brightness: Some(150), fan: Some(100), color_temperature: Some(10000) }).is_ok());
        assert!(ok(QuickSet { brightness: Some(151), ..Default::default() }).is_err());
        assert!(ok(QuickSet { brightness: Some(9), ..Default::default() }).is_err());
        assert!(ok(QuickSet { fan: Some(39), ..Default::default() }).is_err(), "below the safe fan minimum");
        assert!(ok(QuickSet { fan: Some(101), ..Default::default() }).is_err());
        assert!(ok(QuickSet { color_temperature: Some(999), ..Default::default() }).is_err());
        assert!(ok(QuickSet { color_temperature: Some(10001), ..Default::default() }).is_err());
        assert!(ok(QuickSet::default()).is_ok());

        // The unsafe ranges open only when the user turns the limits off.
        let loose = Limits::new(Backend::Beyond, &BeyondSafetyConfig { limit_fan_speed: false, limit_brightness: false, max_brightness: 237, overdrive_fan_safety: true });
        assert!(validate(&QuickSet { fan: Some(0), brightness: Some(237), ..Default::default() }, &loose, Backend::Beyond, ColorTempStatus::Ready).is_ok());

        // Color temperature: refused without the API, accepted while Monado is
        // down (applied when it starts).
        let cct = QuickSet { color_temperature: Some(3000), ..Default::default() };
        assert!(validate(&cct, &beyond, Backend::Beyond, ColorTempStatus::Unsupported).unwrap_err().contains("NemuriXR Monado build"));
        assert!(validate(&cct, &beyond, Backend::Beyond, ColorTempStatus::NoMonado).is_err());
        assert!(validate(&cct, &beyond, Backend::Beyond, ColorTempStatus::Waiting).is_ok());

        // No fan without a Beyond, no brightness without any backend.
        let monado = Limits::new(Backend::Monado, &BeyondSafetyConfig::default());
        assert!(validate(&QuickSet { fan: Some(50), ..Default::default() }, &monado, Backend::Monado, ColorTempStatus::Ready).is_err());
        assert!(validate(&QuickSet { brightness: Some(50), ..Default::default() }, &monado, Backend::None, ColorTempStatus::Ready).is_err());
        assert!(validate(&QuickSet { brightness: Some(100), ..Default::default() }, &monado, Backend::Monado, ColorTempStatus::Ready).is_ok());
    }
}
