// Low battery: turn controllers and trackers off while you sleep. The rules
// (which devices, when, how often) are `nemurixr_core::device_power`; this
// module reads the devices from Monado and turns them off.
//
// Through libmonado, loaded like `display_gain` does (the same libmonado.so the
// `libmonado` crate uses) with a root of its own per look, so a Monado restart
// needs no handling. Turning a device off and telling a controller from a
// tracker need the NemuriXR Monado build (libmonado API 1.16):
//
//   mnd_result_t mnd_root_power_off_device(mnd_root_t *root, uint32_t device_index);
//   MND_PROPERTY_SUPPORTS_POWER_OFF_BOOL = 6, MND_PROPERTY_DEVICE_TYPE_U32 = 7
//
// On a Monado without them the devices and their batteries are still listed
// (for the desktop page) and nothing is turned off.
//
// What the game sees of a device that is off is Monado's "hold pose when off"
// mode (the fork's `mnd_root_set_hold_pose_when_off` / `..._get_...`): its last
// pose, or an untracked device. The `hold_pose` setting is written to Monado
// right before a device is turned off, and Monado keeps it from there.
use std::ffi::{c_char, c_void, CStr};
use std::time::{Duration, Instant};

use libloading::Library;
use nemurixr_core::config::DevicePowerConfig;
use nemurixr_core::device_power::{charge_to_percent, DeviceKind, Reading, Watch};
use serde::Serialize;

use crate::activity::{Category, Level};
use crate::Shared;

type MndRoot = *mut c_void;
type MndResult = i32;
const MND_SUCCESS: MndResult = 0;
const MND_ERROR_UNSUPPORTED_OPERATION: MndResult = -8;
const PROP_SERIAL_STRING: u32 = 1;
const PROP_SUPPORTS_POWER_OFF_BOOL: u32 = 6;
const PROP_DEVICE_TYPE_U32: u32 = 7;
pub const POWER_OFF_SYMBOL: &str = "mnd_root_power_off_device";

type RootCreateFn = unsafe extern "C" fn(*mut MndRoot) -> MndResult;
type RootDestroyFn = unsafe extern "C" fn(*mut MndRoot);
type DeviceCountFn = unsafe extern "C" fn(MndRoot, *mut u32) -> MndResult;
type DeviceInfoFn = unsafe extern "C" fn(MndRoot, u32, *mut u32, *mut *const c_char) -> MndResult;
type InfoStringFn = unsafe extern "C" fn(MndRoot, u32, u32, *mut *const c_char) -> MndResult;
// C `bool` out parameters are taken as bytes (0 / 1).
type InfoBoolFn = unsafe extern "C" fn(MndRoot, u32, u32, *mut u8) -> MndResult;
type InfoU32Fn = unsafe extern "C" fn(MndRoot, u32, u32, *mut u32) -> MndResult;
type BatteryFn = unsafe extern "C" fn(MndRoot, u32, *mut u8, *mut u8, *mut f32) -> MndResult;
type TrackingStateFn = unsafe extern "C" fn(MndRoot, u32, *mut u8, *mut u8) -> MndResult;
type PowerOffFn = unsafe extern "C" fn(MndRoot, u32) -> MndResult;
type SetHoldPoseFn = unsafe extern "C" fn(MndRoot, bool) -> MndResult;
type GetHoldPoseFn = unsafe extern "C" fn(MndRoot, *mut u8) -> MndResult;

/// How often the engine looks at the batteries while devices may be turned off.
const POLL: Duration = Duration::from_secs(60);
/// How often it checks whether they may be (phase, delay, the switch).
const TICK: Duration = Duration::from_secs(5);

/// Whether devices can be turned off, for the desktop page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Connected to a Monado that can turn devices off.
    Ready,
    /// Monado isn't running.
    NotRunning,
    /// This Monado can't turn devices off: needs the NemuriXR Monado build.
    Unsupported,
    /// No libmonado found (no active Monado runtime).
    NoMonado,
}

/// One controller, tracker or other device Monado knows.
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Device {
    pub name: String,
    pub serial: String,
    pub kind: Option<DeviceKind>,
    pub connected: bool,
    pub can_power_off: bool,
    pub battery_percent: Option<u8>,
    pub charging: bool,
    /// With the current settings this device would be turned off once you
    /// have been asleep long enough.
    pub low: bool,
    /// ... and this one as soon as you are asleep.
    pub critical: bool,
}

impl Device {
    fn reading(&self) -> Reading {
        Reading {
            serial: self.serial.clone(),
            kind: self.kind,
            connected: self.connected,
            can_power_off: self.can_power_off,
            battery_percent: self.battery_percent,
            charging: self.charging,
        }
    }

    fn label(&self) -> String {
        match self.battery_percent {
            Some(p) => format!("{} {} ({p} % battery)", self.name, self.serial),
            None => format!("{} {}", self.name, self.serial),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Overview {
    pub status: Status,
    /// Why not `Ready`, in words.
    pub detail: Option<String>,
    /// The devices that have a battery or can be turned off.
    pub devices: Vec<Device>,
}

/// One libmonado connection: the library, its entry points and a root.
struct Session {
    root: MndRoot,
    destroy: RootDestroyFn,
    count: DeviceCountFn,
    info: DeviceInfoFn,
    info_string: InfoStringFn,
    info_bool: InfoBoolFn,
    info_u32: InfoU32Fn,
    battery: BatteryFn,
    /// The fork's 1.9 addition; without it every listed device counts as on.
    tracking_state: Option<TrackingStateFn>,
    /// `None` on a Monado without API 1.16.
    power_off: Option<PowerOffFn>,
    /// Monado's "hold pose when off" mode (set, get); `None` on a stock Monado.
    hold_pose: Option<(SetHoldPoseFn, GetHoldPoseFn)>,
    /// Keeps the entry points above valid.
    _lib: Library,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the root came from `mnd_root_create` and is destroyed once.
        unsafe { (self.destroy)(&mut self.root) };
    }
}

impl Session {
    fn open() -> Result<Self, (Status, String)> {
        let (lib, path) = crate::display_gain::open_libmonado().map_err(|e| (Status::NoMonado, e))?;
        // Only knock when the service is up (a failed connect makes libmonado
        // log an error every time).
        if !crate::overlay_launcher::monado_present() {
            return Err((Status::NotRunning, "Monado isn't running".into()));
        }
        let missing = |name: &str| (Status::NoMonado, format!("{} has no {name}", path.display()));
        // SAFETY: the symbol types match libmonado's monado.h declarations.
        unsafe {
            let create = *lib.get::<RootCreateFn>(b"mnd_root_create\0").map_err(|_| missing("mnd_root_create"))?;
            let destroy = *lib.get::<RootDestroyFn>(b"mnd_root_destroy\0").map_err(|_| missing("mnd_root_destroy"))?;
            let count = *lib
                .get::<DeviceCountFn>(b"mnd_root_get_device_count\0")
                .map_err(|_| missing("mnd_root_get_device_count"))?;
            let info = *lib
                .get::<DeviceInfoFn>(b"mnd_root_get_device_info\0")
                .map_err(|_| missing("mnd_root_get_device_info"))?;
            let info_string = *lib
                .get::<InfoStringFn>(b"mnd_root_get_device_info_string\0")
                .map_err(|_| missing("mnd_root_get_device_info_string"))?;
            let info_bool = *lib
                .get::<InfoBoolFn>(b"mnd_root_get_device_info_bool\0")
                .map_err(|_| missing("mnd_root_get_device_info_bool"))?;
            let info_u32 = *lib
                .get::<InfoU32Fn>(b"mnd_root_get_device_info_u32\0")
                .map_err(|_| missing("mnd_root_get_device_info_u32"))?;
            let battery = *lib
                .get::<BatteryFn>(b"mnd_root_get_device_battery_status\0")
                .map_err(|_| missing("mnd_root_get_device_battery_status"))?;
            let tracking_state = lib.get::<TrackingStateFn>(b"mnd_root_get_device_tracking_state\0").ok().map(|s| *s);
            let power_off = lib.get::<PowerOffFn>(POWER_OFF_SYMBOL.as_bytes()).ok().map(|s| *s);
            let set_hold = lib.get::<SetHoldPoseFn>(b"mnd_root_set_hold_pose_when_off\0").ok().map(|s| *s);
            let get_hold = lib.get::<GetHoldPoseFn>(b"mnd_root_get_hold_pose_when_off\0").ok().map(|s| *s);
            let mut root: MndRoot = std::ptr::null_mut();
            if create(&mut root) != MND_SUCCESS || root.is_null() {
                return Err((Status::NotRunning, "couldn't connect to Monado".into()));
            }
            Ok(Session {
                root,
                destroy,
                count,
                info,
                info_string,
                info_bool,
                info_u32,
                battery,
                tracking_state,
                power_off,
                hold_pose: set_hold.zip(get_hold),
                _lib: lib,
            })
        }
    }

    /// Every device with a battery or that can be turned off, with its list
    /// index (valid for this session only).
    fn devices(&self) -> Result<Vec<(u32, Device)>, String> {
        let mut n = 0u32;
        // SAFETY (this and the calls below): valid root and out pointers; the
        // strings libmonado hands out live as long as the root and are copied.
        if unsafe { (self.count)(self.root, &mut n) } != MND_SUCCESS {
            return Err("couldn't read Monado's device list".into());
        }
        let mut out = Vec::new();
        for index in 0..n {
            let (mut name_id, mut c_name) = (0u32, std::ptr::null::<c_char>());
            if unsafe { (self.info)(self.root, index, &mut name_id, &mut c_name) } != MND_SUCCESS {
                continue;
            }
            let mut c_serial = std::ptr::null::<c_char>();
            let has_serial =
                unsafe { (self.info_string)(self.root, index, PROP_SERIAL_STRING, &mut c_serial) } == MND_SUCCESS;
            let text = |p: *const c_char| {
                if p.is_null() {
                    String::new()
                } else {
                    // SAFETY: a NUL-terminated string owned by the root.
                    unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().to_string()
                }
            };
            let (name, serial) = (text(c_name), if has_serial { text(c_serial) } else { String::new() });

            // Both properties came with the power-off call; an older libmonado
            // would only complain about them.
            let (mut can_power_off, mut kind) = (false, None);
            if self.power_off.is_some() {
                let mut b = 0u8;
                can_power_off = unsafe { (self.info_bool)(self.root, index, PROP_SUPPORTS_POWER_OFF_BOOL, &mut b) }
                    == MND_SUCCESS
                    && b != 0;
                let mut t = 0u32;
                if unsafe { (self.info_u32)(self.root, index, PROP_DEVICE_TYPE_U32, &mut t) } == MND_SUCCESS {
                    kind = DeviceKind::from_monado(t, can_power_off);
                }
            }

            let (mut present, mut charging, mut charge) = (0u8, 0u8, 0f32);
            let has_battery = unsafe { (self.battery)(self.root, index, &mut present, &mut charging, &mut charge) }
                == MND_SUCCESS
                && present != 0;
            let battery_percent = if has_battery { charge_to_percent(charge) } else { None };

            let connected = match self.tracking_state {
                Some(state) => {
                    let (mut connected, mut tracking) = (0u8, 0u8);
                    match unsafe { state(self.root, index, &mut connected, &mut tracking) } {
                        MND_SUCCESS => connected != 0,
                        // The device doesn't say: it is listed, so it is there.
                        _ => true,
                    }
                }
                None => true,
            };

            if battery_percent.is_none() && !can_power_off {
                continue;
            }
            out.push((
                index,
                Device {
                    name,
                    serial,
                    kind,
                    connected,
                    can_power_off,
                    battery_percent,
                    charging: has_battery && charging != 0,
                    low: false,
                    critical: false,
                },
            ));
        }
        Ok(out)
    }
}

/// What Monado has right now. `cfg` only fills in `Device::low`.
pub fn overview(cfg: &DevicePowerConfig) -> Overview {
    let session = match Session::open() {
        Ok(s) => s,
        Err((status, detail)) => return Overview { status, detail: Some(detail), devices: Vec::new() },
    };
    let devices = match session.devices() {
        Ok(d) => d,
        Err(e) => return Overview { status: Status::NotRunning, detail: Some(e), devices: Vec::new() },
    };
    let devices = devices
        .into_iter()
        .map(|(_, mut d)| {
            let reading = d.reading();
            d.low = cfg.is_low(&reading);
            d.critical = cfg.is_critical(&reading);
            d
        })
        .collect();
    if session.power_off.is_none() {
        return Overview {
            status: Status::Unsupported,
            detail: Some(format!("this Monado has no {POWER_OFF_SYMBOL} (needs the NemuriXR Monado build)")),
            devices,
        };
    }
    Overview { status: Status::Ready, detail: None, devices }
}

impl Session {
    /// Make Monado's "hold pose when off" mode `hold`, if it isn't already.
    fn ensure_hold_pose(&self, hold: bool) {
        let Some((set, get)) = self.hold_pose else {
            log::info!("low battery power-off: this Monado has no hold-pose mode, leaving it as it is");
            return;
        };
        let mut current = 0u8;
        // SAFETY: valid root and out pointer.
        if unsafe { get(self.root, &mut current) } == MND_SUCCESS && (current != 0) == hold {
            return;
        }
        // SAFETY: valid root.
        match unsafe { set(self.root, hold) } {
            MND_SUCCESS => log::info!(
                "low battery power-off: Monado now {} of devices that are off",
                if hold { "holds the last pose" } else { "reports no pose" }
            ),
            rc => log::warn!("low battery power-off: couldn't set Monado's hold-pose mode ({rc})"),
        }
    }
}

/// Turn the device with this serial off, after making Monado hold (or not) the
/// pose of devices that are off. `Ok` once Monado has taken the request; the
/// device goes dark a moment later.
pub fn power_off(serial: &str, hold_pose: bool) -> Result<(), String> {
    let session = Session::open().map_err(|(_, detail)| detail)?;
    let Some(power_off) = session.power_off else {
        return Err(format!("this Monado has no {POWER_OFF_SYMBOL} (needs the NemuriXR Monado build)"));
    };
    let devices = session.devices()?;
    let Some((index, device)) = devices.iter().find(|(_, d)| d.serial == serial) else {
        return Err(format!("no device with serial {serial}"));
    };
    if !device.can_power_off {
        return Err(format!("{} can't be turned off", device.name));
    }
    session.ensure_hold_pose(hold_pose);
    // SAFETY: valid root; the index is from this session's device list.
    match unsafe { power_off(session.root, *index) } {
        MND_SUCCESS => Ok(()),
        MND_ERROR_UNSUPPORTED_OPERATION => Err(format!("{} can't be turned off", device.name)),
        rc => Err(format!("{POWER_OFF_SYMBOL} failed ({rc})")),
    }
}

/// The engine's watcher: while devices may be turned off (asleep: critical
/// batteries at once, low ones after the delay), look at the batteries every
/// minute and turn off the ones at or below the threshold of the moment.
pub fn spawn(engine: Shared) {
    std::thread::spawn(move || {
        let mut watch = Watch::default();
        let mut last_poll: Option<Instant> = None;
        // The threshold of the last tick, to log when it changes.
        let mut watching: Option<u8> = None;
        // The last reason nothing could be done, logged once per change.
        let mut blocked: Option<String> = None;
        loop {
            std::thread::sleep(TICK);
            let (cfg, threshold) = {
                let g = engine.lock().unwrap();
                let cfg = g.config.device_power.clone();
                let threshold = cfg.threshold_now(g.state.sleep_phase, g.sleep_started.map(|t| t.elapsed()));
                (cfg, threshold)
            };
            let Some(threshold) = threshold else {
                if watching.is_some() {
                    log::info!("low battery power-off: no longer watching");
                }
                watching = None;
                watch.reset();
                last_poll = None;
                blocked = None;
                continue;
            };
            if watching != Some(threshold) {
                log::info!("low battery power-off: asleep, turning off devices at {threshold} % or less");
                watching = Some(threshold);
            }
            if last_poll.is_some_and(|t| t.elapsed() < POLL) {
                continue;
            }
            last_poll = Some(Instant::now());

            let seen = overview(&cfg);
            if seen.status != Status::Ready {
                let why = seen.detail.unwrap_or_else(|| "unavailable".into());
                if blocked.as_deref() != Some(why.as_str()) {
                    log::info!("low battery power-off: nothing to do, {why}");
                    blocked = Some(why);
                }
                continue;
            }
            blocked = None;

            let readings: Vec<Reading> = seen.devices.iter().map(Device::reading).collect();
            let decisions = watch.poll(&cfg, threshold, &readings);
            let label = |serial: &str| {
                seen.devices.iter().find(|d| d.serial == serial).map(Device::label).unwrap_or_else(|| serial.to_string())
            };
            for serial in &decisions.went_off {
                log::info!("low battery power-off: {} is off", label(serial));
            }
            for serial in &decisions.gave_up {
                log::warn!("low battery power-off: {} stayed on, leaving it for this sleep", label(serial));
                engine.lock().unwrap().record(
                    Category::Devices,
                    Level::Warning,
                    format!("Low battery: {} stayed on after being turned off, left on for this sleep", label(serial)),
                );
            }
            for serial in &decisions.power_off {
                match power_off(serial, cfg.hold_pose) {
                    Ok(()) => {
                        log::info!("low battery power-off: turning off {}", label(serial));
                        engine.lock().unwrap().notify(Category::Devices, format!("Low battery: turned off {}", label(serial)));
                    }
                    Err(e) => {
                        log::warn!("low battery power-off: couldn't turn off {}: {e}", label(serial));
                        engine.lock().unwrap().record(
                            Category::Devices,
                            Level::Warning,
                            format!("Low battery: couldn't turn off {}: {e}", label(serial)),
                        );
                    }
                }
            }
        }
    });
}

/// The devices and whether they can be turned off (Settings page).
#[tauri::command]
pub async fn device_power_overview(engine: tauri::State<'_, Shared>) -> Result<Overview, String> {
    let cfg = engine.lock().unwrap().config.device_power.clone();
    Ok(overview(&cfg))
}

/// Turn one device off now (the Low Battery page's "Turn off" button).
#[tauri::command]
pub async fn device_power_off(engine: tauri::State<'_, Shared>, serial: String) -> Result<(), String> {
    let hold_pose = engine.lock().unwrap().config.device_power.hold_pose;
    let result = power_off(&serial, hold_pose);
    match &result {
        Ok(()) => log::info!("turning off {serial} (asked from Settings)"),
        Err(e) => log::warn!("couldn't turn off {serial}: {e}"),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns off the device whose serial is in `NEMURIXR_TEST_POWER_OFF`:
    /// `NEMURIXR_TEST_POWER_OFF=LHR-... cargo test live_power_off -- --ignored --nocapture`.
    #[test]
    #[ignore = "turns a real device off"]
    fn live_power_off() {
        let serial = std::env::var("NEMURIXR_TEST_POWER_OFF").expect("set NEMURIXR_TEST_POWER_OFF to a serial");
        println!("power_off({serial}): {:?}", power_off(&serial, true));
    }

    /// Reads the devices of the running Monado (read-only) and prints them:
    /// `cargo test live_overview -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a running Monado"]
    fn live_overview() {
        let seen = overview(&DevicePowerConfig { enabled: true, ..Default::default() });
        println!("status: {:?} ({:?})", seen.status, seen.detail);
        for d in &seen.devices {
            println!("{d:?}");
        }
        // Everything Monado lists, also what the overview leaves out.
        if let Ok(session) = Session::open() {
            let mut n = 0u32;
            unsafe { (session.count)(session.root, &mut n) };
            for index in 0..n {
                let (mut present, mut charging, mut charge) = (9u8, 9u8, -1f32);
                let rc = unsafe { (session.battery)(session.root, index, &mut present, &mut charging, &mut charge) };
                let (mut connected, mut tracking) = (9u8, 9u8);
                let rc2 = session.tracking_state.map(|f| unsafe { f(session.root, index, &mut connected, &mut tracking) });
                let mut device_type = 99u32;
                let rc3 = unsafe { (session.info_u32)(session.root, index, PROP_DEVICE_TYPE_U32, &mut device_type) };
                println!("raw {index}: type rc={rc3} type={device_type}");
                println!("raw {index}: battery rc={rc} present={present} charging={charging} charge={charge}; state rc={rc2:?} connected={connected} tracking={tracking}");
            }
        }
    }
}
