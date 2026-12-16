// Tracking guard: play a recorded pose for a headset, controller or tracker
// that slipped, fell off or lost tracking while you sleep. The steps of a
// sleep and what to report for each device are `nemurixr_core::tracking_guard`;
// this module reads the devices from Monado, overrides their poses, plays the
// sounds and keeps the recordings.
//
// Through libmonado, loaded like `display_gain` does (the same libmonado.so the
// `libmonado` crate uses). Overriding a pose needs the NemuriXR Monado build
// (libmonado API 1.17):
//
//   mnd_result_t mnd_root_set_device_pose_override(mnd_root_t *root, uint32_t device_index,
//                                                  const mnd_pose_t *pose,
//                                                  int64_t reach_in_ns, int64_t timeout_ns);
//   mnd_result_t mnd_root_clear_device_pose_override(mnd_root_t *root, uint32_t device_index);
//   mnd_result_t mnd_root_get_device_real_pose(mnd_root_t *root, uint32_t device_index,
//                                              mnd_pose_t *out_pose, bool *out_tracked);
//   MND_PROPERTY_SUPPORTS_POSE_OVERRIDE_BOOL = 8
//
// An override is a path of poses, each sent a little ahead of its time, which
// Monado interpolates; it ends by itself a second after the last pose. So a
// NemuriXR that crashes or is killed gives every device back, and nothing has
// to be cleaned up on quit.
//
// Monado shows an override to apps only (the game). Its compositor and the
// overlays, ours included, keep the real poses: with the headset played the
// game's picture stays put in the room instead of sticking to the face, and
// the menu can be pointed at with hands the game sees lying still.
use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libloading::Library;
use nemurixr_core::config::TrackingGuardConfig;
use nemurixr_core::tracking_guard::{
    Calibration, Command, Cue, DeviceKind, DeviceMode, Event, Group, Guard, Input, LeftOut, Pace, Pose, Reading,
    Recording, RecordingAction, RecordingInfo, Stage, MAX_RECORDING_NAME,
};
use nemurixr_core::SleepPhase;
use serde::Serialize;

use crate::activity::{Category, Level};
use crate::Shared;

type MndRoot = *mut c_void;
type MndResult = i32;
const MND_SUCCESS: MndResult = 0;
const PROP_SERIAL_STRING: u32 = 1;
const PROP_DEVICE_TYPE_U32: u32 = 7;
const PROP_SUPPORTS_POSE_OVERRIDE_BOOL: u32 = 8;
/// `MND_SPACE_REFERENCE_TYPE_STAGE`: the playspace, which playspace movers
/// (WayVR's space drag) offset.
const REFERENCE_STAGE: u32 = 3;
pub const OVERRIDE_SYMBOL: &str = "mnd_root_set_device_pose_override";

/// libmonado's `mnd_pose_t`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MndPose {
    /// x, y, z, w
    orientation: [f32; 4],
    position: [f32; 3],
}

type RootCreateFn = unsafe extern "C" fn(*mut MndRoot) -> MndResult;
type RootDestroyFn = unsafe extern "C" fn(*mut MndRoot);
type DeviceCountFn = unsafe extern "C" fn(MndRoot, *mut u32) -> MndResult;
type DeviceInfoFn = unsafe extern "C" fn(MndRoot, u32, *mut u32, *mut *const c_char) -> MndResult;
type InfoStringFn = unsafe extern "C" fn(MndRoot, u32, u32, *mut *const c_char) -> MndResult;
// C `bool` out parameters are taken as bytes (0 / 1).
type InfoBoolFn = unsafe extern "C" fn(MndRoot, u32, u32, *mut u8) -> MndResult;
type InfoU32Fn = unsafe extern "C" fn(MndRoot, u32, u32, *mut u32) -> MndResult;
type TrackingStateFn = unsafe extern "C" fn(MndRoot, u32, *mut u8, *mut u8) -> MndResult;
type SetOverrideFn = unsafe extern "C" fn(MndRoot, u32, *const MndPose, i64, i64) -> MndResult;
type ClearOverrideFn = unsafe extern "C" fn(MndRoot, u32) -> MndResult;
type RealPoseFn = unsafe extern "C" fn(MndRoot, u32, *mut MndPose, *mut u8) -> MndResult;
type GetSpaceOffsetFn = unsafe extern "C" fn(MndRoot, u32, *mut MndPose) -> MndResult;
type SetSpaceOffsetFn = unsafe extern "C" fn(MndRoot, u32, *const MndPose) -> MndResult;

/// A pose sent now is where the device is this much later: more than the time
/// between two ticks plus what apps predict ahead, so Monado always has the
/// next pose to move to.
const REACH_IN: Duration = Duration::from_millis(100);
/// Without a new pose for this long Monado gives the device back.
const OVERRIDE_TIMEOUT: Duration = Duration::from_secs(1);
/// How often the guard is ticked.
const FAST: Duration = Duration::from_millis(33);
/// How often a replay moves the playspace between ticks. Monado has no path
/// for the offset as for poses: each frame shows the one set last, so set at
/// the tick rate a turn steps.
const STAGE_STEP: Duration = Duration::from_millis(4);
const SLOW: Duration = Duration::from_millis(100);
const IDLE: Duration = Duration::from_millis(250);
/// How often the device list is read again (devices come and go).
const RELIST: Duration = Duration::from_secs(2);
/// After a connection that failed, the next try: this long after the first
/// failure, twice as long after each further one, up to `RECONNECT_MAX`.
const RECONNECT: Duration = Duration::from_secs(3);
const RECONNECT_MAX: Duration = Duration::from_secs(60);
/// A button press the overlay reports counts as "the user is doing something"
/// for this long.
const ACTIVE_FOR: Duration = Duration::from_millis(1500);
/// How many recordings are kept on disk.
const KEEP_RECORDINGS: usize = 10;

/// Whether poses can be overridden, for the Settings page.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    /// Connected to a Monado that can override poses.
    Ready,
    /// Monado isn't running.
    NotRunning,
    /// This Monado can't override poses: needs the NemuriXR Monado build.
    Unsupported,
    /// No libmonado found (no active Monado runtime).
    NoMonado,
}

/// One device Monado knows whose pose can be overridden.
#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Device {
    pub name: String,
    pub serial: String,
    pub kind: DeviceKind,
    /// Powered on and fully tracked right now.
    pub tracked: bool,
    /// The body part it counts as with the current settings (a tracker with
    /// no role set: from where it is right now).
    pub group: Group,
}

#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct Overview {
    pub support: Support,
    /// Why not `Ready`, in words.
    pub detail: Option<String>,
    pub devices: Vec<Device>,
}

struct Slot {
    index: u32,
    serial: String,
    name: String,
    kind: DeviceKind,
}

/// One libmonado connection: the library, its entry points, a root, and the
/// devices as last listed.
struct Session {
    root: MndRoot,
    destroy: RootDestroyFn,
    count: DeviceCountFn,
    info: DeviceInfoFn,
    info_string: InfoStringFn,
    info_bool: InfoBoolFn,
    info_u32: InfoU32Fn,
    tracking_state: Option<TrackingStateFn>,
    set_override: SetOverrideFn,
    clear_override: ClearOverrideFn,
    real_pose: RealPoseFn,
    stage_offset: Option<(GetSpaceOffsetFn, SetSpaceOffsetFn)>,
    slots: Vec<Slot>,
    listed: Instant,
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
    fn open() -> Result<Self, (Support, String)> {
        let (lib, path) = crate::display_gain::open_libmonado().map_err(|e| (Support::NoMonado, e))?;
        let missing = |name: &str| (Support::NoMonado, format!("{} has no {name}", path.display()));
        let unsupported = || {
            (Support::Unsupported, format!("this Monado has no {OVERRIDE_SYMBOL} (needs the NemuriXR Monado build)"))
        };
        // SAFETY: the symbol types match libmonado's monado.h declarations.
        unsafe {
            // The three calls came together, with the property.
            let set_override = *lib.get::<SetOverrideFn>(OVERRIDE_SYMBOL.as_bytes()).map_err(|_| unsupported())?;
            let clear_override = *lib
                .get::<ClearOverrideFn>(b"mnd_root_clear_device_pose_override\0")
                .map_err(|_| unsupported())?;
            let real_pose = *lib.get::<RealPoseFn>(b"mnd_root_get_device_real_pose\0").map_err(|_| unsupported())?;
            // Only knock when the service is up (a failed connect makes
            // libmonado log an error every time).
            if !crate::overlay_launcher::monado_present() {
                return Err((Support::NotRunning, "Monado isn't running".into()));
            }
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
            let tracking_state = lib.get::<TrackingStateFn>(b"mnd_root_get_device_tracking_state\0").ok().map(|s| *s);
            let get_offset = lib.get::<GetSpaceOffsetFn>(b"mnd_root_get_reference_space_offset\0").ok().map(|s| *s);
            let set_offset = lib.get::<SetSpaceOffsetFn>(b"mnd_root_set_reference_space_offset\0").ok().map(|s| *s);
            let mut root: MndRoot = std::ptr::null_mut();
            if create(&mut root) != MND_SUCCESS || root.is_null() {
                return Err((Support::NotRunning, "couldn't connect to Monado".into()));
            }
            let mut session = Session {
                root,
                destroy,
                count,
                info,
                info_string,
                info_bool,
                info_u32,
                tracking_state,
                set_override,
                clear_override,
                real_pose,
                stage_offset: get_offset.zip(set_offset),
                slots: Vec::new(),
                listed: Instant::now(),
                _lib: lib,
            };
            session.list().map_err(|e| (Support::NotRunning, e))?;
            Ok(session)
        }
    }

    /// Read the device list again: the devices whose pose can be overridden.
    fn list(&mut self) -> Result<(), String> {
        let mut n = 0u32;
        // SAFETY (this and the calls below): valid root and out pointers; the
        // strings libmonado hands out live as long as the root and are copied.
        // Asking for the count makes libmonado read the list again.
        if unsafe { (self.count)(self.root, &mut n) } != MND_SUCCESS {
            return Err("couldn't read Monado's device list".into());
        }
        let mut slots = Vec::new();
        for index in 0..n {
            let mut can = 0u8;
            if unsafe { (self.info_bool)(self.root, index, PROP_SUPPORTS_POSE_OVERRIDE_BOOL, &mut can) } != MND_SUCCESS
                || can == 0
            {
                continue;
            }
            let mut device_type = 0u32;
            if unsafe { (self.info_u32)(self.root, index, PROP_DEVICE_TYPE_U32, &mut device_type) } != MND_SUCCESS {
                continue;
            }
            let Some(kind) = DeviceKind::from_monado(device_type, true) else { continue };
            let text = |p: *const c_char| {
                if p.is_null() {
                    String::new()
                } else {
                    // SAFETY: a NUL-terminated string owned by the root.
                    unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().to_string()
                }
            };
            let (mut name_id, mut c_name) = (0u32, std::ptr::null::<c_char>());
            if unsafe { (self.info)(self.root, index, &mut name_id, &mut c_name) } != MND_SUCCESS {
                continue;
            }
            let mut c_serial = std::ptr::null::<c_char>();
            if unsafe { (self.info_string)(self.root, index, PROP_SERIAL_STRING, &mut c_serial) } != MND_SUCCESS {
                continue;
            }
            let serial = text(c_serial);
            // Without a serial there is nothing to know it by over a restart.
            if serial.is_empty() {
                continue;
            }
            slots.push(Slot { index, serial, name: text(c_name), kind });
        }
        self.slots = slots;
        self.listed = Instant::now();
        Ok(())
    }

    /// Where every device really is. `Err` when the connection is gone.
    fn read(&mut self) -> Result<Vec<Reading>, String> {
        if self.listed.elapsed() >= RELIST {
            self.list()?;
        }
        let mut out = Vec::with_capacity(self.slots.len());
        for slot in &self.slots {
            let (mut pose, mut tracked) = (MndPose::default(), 0u8);
            // SAFETY: valid root, an index from this root's list, valid out pointers.
            if unsafe { (self.real_pose)(self.root, slot.index, &mut pose, &mut tracked) } != MND_SUCCESS {
                return Err("couldn't read a device's pose".into());
            }
            let connected = match self.tracking_state {
                Some(state) => {
                    let (mut connected, mut tracking) = (0u8, 0u8);
                    // SAFETY: as above.
                    match unsafe { state(self.root, slot.index, &mut connected, &mut tracking) } {
                        MND_SUCCESS => connected != 0 && tracking != 0,
                        // The device doesn't say: the pose's flags are all there is.
                        _ => true,
                    }
                }
                None => true,
            };
            out.push(Reading {
                serial: slot.serial.clone(),
                kind: slot.kind,
                pose: Pose { pos: pose.position, rot: pose.orientation },
                tracked: tracked != 0 && connected,
            });
        }
        Ok(out)
    }

    /// Where the playspace is: the STAGE reference space's offset.
    fn stage(&self) -> Option<Pose> {
        let (get, _) = self.stage_offset?;
        let mut pose = MndPose::default();
        // SAFETY: valid root and out pointer.
        let rc = unsafe { get(self.root, REFERENCE_STAGE, &mut pose) };
        (rc == MND_SUCCESS).then_some(Pose { pos: pose.position, rot: pose.orientation })
    }

    fn set_stage(&self, at: &Pose) -> Result<(), String> {
        let Some((_, set)) = self.stage_offset else { return Ok(()) };
        let p = MndPose { orientation: at.rot, position: at.pos };
        // SAFETY: valid root and pose.
        let rc = unsafe { set(self.root, REFERENCE_STAGE, &p) };
        (rc == MND_SUCCESS).then_some(()).ok_or_else(|| format!("mnd_root_set_reference_space_offset failed ({rc})"))
    }

    fn index_of(&self, serial: &str) -> Option<u32> {
        self.slots.iter().find(|s| s.serial == serial).map(|s| s.index)
    }

    /// Report `pose` in place of the device's own. A device that isn't listed
    /// (it went away) is skipped.
    fn set(&self, serial: &str, pose: &Pose) -> Result<(), String> {
        let Some(index) = self.index_of(serial) else { return Ok(()) };
        let p = MndPose { orientation: pose.rot, position: pose.pos };
        // SAFETY: valid root, an index from this root's list, a valid pose.
        let rc = unsafe {
            (self.set_override)(self.root, index, &p, REACH_IN.as_nanos() as i64, OVERRIDE_TIMEOUT.as_nanos() as i64)
        };
        (rc == MND_SUCCESS).then_some(()).ok_or_else(|| format!("{OVERRIDE_SYMBOL} failed ({rc})"))
    }

    fn clear(&self, serial: &str) {
        if let Some(index) = self.index_of(serial) {
            // SAFETY: valid root, an index from this root's list.
            unsafe { (self.clear_override)(self.root, index) };
        }
    }
}

/// The devices whose pose can be overridden, and whether it can be (Settings page).
pub fn overview(cfg: &TrackingGuardConfig) -> Overview {
    let mut session = match Session::open() {
        Ok(s) => s,
        Err((support, detail)) => return Overview { support, detail: Some(detail), devices: Vec::new() },
    };
    let readings = match session.read() {
        Ok(r) => r,
        Err(e) => return Overview { support: Support::NotRunning, detail: Some(e), devices: Vec::new() },
    };
    let head = readings.iter().find(|r| r.kind == DeviceKind::Headset && r.tracked).map(|r| r.pose);
    let devices = session
        .slots
        .iter()
        .zip(&readings)
        .map(|(slot, r)| Device {
            name: slot.name.clone(),
            serial: slot.serial.clone(),
            kind: slot.kind,
            tracked: r.tracked,
            group: cfg.group_of(&slot.serial, slot.kind, &r.pose, head.as_ref().filter(|_| r.tracked)),
        })
        .collect();
    Overview { support: Support::Ready, detail: None, devices }
}

/// The folder the recordings are kept in.
fn recordings_dir() -> PathBuf {
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{}/.local/share", std::env::var("HOME").unwrap_or_default()));
    PathBuf::from(base).join("nemurixr").join("tracking-guard")
}

/// Keep a recording on disk (the newest `KEEP_RECORDINGS` are kept). They are
/// a record of the nights: every sleep makes its own, none is played again.
fn save_recording(rec: &Recording) {
    let dir = recordings_dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log::warn!("tracking guard: couldn't create {}: {e}", dir.display());
        return;
    }
    let path = dir.join(format!("recording-{}.json", rec.recorded_at));
    match serde_json::to_vec(rec) {
        Ok(json) => match std::fs::write(&path, json) {
            Ok(()) => log::info!("tracking guard: recording kept in {}", path.display()),
            Err(e) => log::warn!("tracking guard: couldn't write {}: {e}", path.display()),
        },
        Err(e) => log::warn!("tracking guard: couldn't serialise the recording: {e}"),
    }
    // The names sort by time.
    let mut old: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("recording-") && n.ends_with(".json"))
        })
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(KEEP_RECORDINGS);
    for p in old.into_iter().take(extra) {
        let _ = std::fs::remove_file(p);
    }
}

/// Whether `id` names a recording file (and nothing outside the folder).
fn valid_id(id: &str) -> bool {
    ["recording-", "saved-"]
        .iter()
        .filter_map(|prefix| id.strip_prefix(prefix))
        .any(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn recording_path(id: &str) -> PathBuf {
    recordings_dir().join(format!("{id}.json"))
}

fn load_recording(id: &str) -> Result<Recording, String> {
    if !valid_id(id) {
        return Err(format!("No recording called {id}"));
    }
    let bytes = std::fs::read(recording_path(id)).map_err(|e| format!("Couldn't read the recording {id}: {e}"))?;
    let rec: Recording = serde_json::from_slice(&bytes).map_err(|e| format!("The recording {id} is damaged: {e}"))?;
    if !rec.is_valid() {
        return Err(format!("The recording {id} is damaged"));
    }
    Ok(rec)
}

fn write_recording(id: &str, rec: &Recording) -> Result<(), String> {
    let json = serde_json::to_vec(rec).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(recordings_dir()).map_err(|e| e.to_string())?;
    std::fs::write(recording_path(id), json).map_err(|e| format!("Couldn't save the recording: {e}"))
}

/// The recordings on disk, saved ones first, each newest first.
fn list_recordings() -> Vec<RecordingInfo> {
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(default)]
        name: Option<String>,
        recorded_at: u64,
        tracks: Vec<serde::de::IgnoredAny>,
    }
    let mut list: Vec<RecordingInfo> = std::fs::read_dir(recordings_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?.to_string();
            if !valid_id(&id) {
                return None;
            }
            let head: Head = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            Some(RecordingInfo { id, name: head.name, recorded_at: head.recorded_at, devices: head.tracks.len() })
        })
        .collect();
    list.sort_by_key(|r| std::cmp::Reverse((r.name.is_some(), r.recorded_at)));
    list
}

fn publish_recordings(engine: &Shared) {
    let list = list_recordings();
    let mut g = engine.lock().unwrap();
    if g.state.tracking_guard.recordings != list {
        g.state.tracking_guard.recordings = list;
    }
}

/// The name a recording is saved under when none is given: how you lay in it and when.
fn default_name(rec: &Recording, cfg: &TrackingGuardConfig) -> String {
    use chrono::TimeZone;
    let lying = cfg.position_for(&rec.lying).map(|i| cfg.positions[i].name.clone()).unwrap_or_else(|| rec.lying.name().into());
    match chrono::Local.timestamp_opt(rec.recorded_at as i64, 0).single() {
        Some(t) => format!("{lying}, {}", t.format("%-d %b %H:%M")),
        None => lying,
    }
}

fn clean_name(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MAX_RECORDING_NAME).collect()
}

/// Keep `rec` as a saved recording, under its name or else a made-up one.
/// Returns the name.
fn save_named(mut rec: Recording, cfg: &TrackingGuardConfig) -> Result<String, String> {
    let name = rec.name.take().unwrap_or_else(|| default_name(&rec, cfg));
    rec.name = Some(name.clone());
    let millis = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    write_recording(&format!("saved-{millis}"), &rec)?;
    Ok(name)
}

/// Carry out a recording action in the guard thread.
fn run_recording_action(guard: &mut Guard, cfg: &TrackingGuardConfig, action: RecordingAction) -> Result<String, String> {
    match action {
        RecordingAction::Save { id, name } => {
            let mut rec = match id {
                Some(id) => load_recording(&id)?,
                None => guard.recording().cloned().ok_or("There is no recording in use to save")?,
            };
            rec.name = Some(clean_name(&name)).filter(|n| !n.is_empty());
            let name = save_named(rec, cfg)?;
            Ok(format!("Recording saved as “{name}”"))
        }
        RecordingAction::Play { id } => {
            let rec = load_recording(&id)?;
            let what = rec.name.clone().unwrap_or_else(|| default_name(&rec, cfg));
            log::info!("tracking guard: playing {id} ({what}) on {} devices", rec.tracks.len());
            guard.replay(rec);
            Ok(format!("Playing “{what}”. Stop it from the tracking guard page"))
        }
        RecordingAction::Stop => {
            guard.stop_replay();
            Ok("Stopped playing the recording: every device tracks again".into())
        }
        RecordingAction::Rename { id, name } => {
            let name = clean_name(&name);
            if name.is_empty() {
                return Err("A saved recording needs a name".into());
            }
            if !id.starts_with("saved-") {
                return Err("Save the recording first, then rename it".into());
            }
            let mut rec = load_recording(&id)?;
            rec.name = Some(name.clone());
            write_recording(&id, &rec)?;
            Ok(format!("Renamed to “{name}”"))
        }
        RecordingAction::Delete { id } => {
            if !(valid_id(&id) && id.starts_with("saved-")) {
                return Err("Only saved recordings can be deleted".into());
            }
            std::fs::remove_file(recording_path(&id)).map_err(|e| format!("Couldn't delete the recording: {e}"))?;
            Ok("Recording deleted".into())
        }
    }
}

/// Queue a recording action for the guard thread. `Err` says why it can't
/// be done right now.
pub(crate) fn recording_request(engine: &mut crate::Engine, action: RecordingAction) -> Result<(), String> {
    match &action {
        RecordingAction::Play { .. } => {
            if engine.state.tracking_guard.status.stage.is_calibrating() {
                return Err("A calibration is running".into());
            }
            probe()?;
        }
        RecordingAction::Save { id: None, .. } if engine.state.tracking_guard.status.stage != Stage::Watching => {
            return Err("There is no recording in use to save".into());
        }
        _ => {}
    }
    engine.guard.recording_actions.push(action);
    Ok(())
}

/// A failure is logged once, until it changes.
fn move_playspace(session: &Session, at: &Pose, last_error: &mut Option<String>) {
    let result = session.set_stage(at).err();
    if let (Some(e), false) = (&result, result == *last_error) {
        log::warn!("tracking guard: couldn't move the playspace: {e}");
    }
    *last_error = result;
}

fn log_left_out(left_out: &[LeftOut]) {
    for l in left_out {
        log::info!("tracking guard:   {} {} was never tracked while recording, it is left out", l.kind.label(), l.serial);
    }
}

fn describe(result: &Calibration) -> String {
    result.ranges.iter().map(|(g, (cm, deg))| format!("{} {cm} cm / {deg}°", g.label().to_lowercase())).collect::<Vec<_>>().join(", ")
}

/// What the engine keeps for the guard between its ticks.
#[derive(Default)]
pub(crate) struct Requests {
    /// A command from the desktop page or the overlay, for the next tick.
    command: Option<Command>,
    /// The overlay last said the user is doing something on purpose.
    active_at: Option<Instant>,
    /// Device modes set since the last tick, in order.
    modes: Vec<(String, DeviceMode)>,
    recording_actions: Vec<RecordingAction>,
}

impl Requests {
    pub(crate) fn user_active(&mut self) {
        self.active_at = Some(Instant::now());
    }
}

/// Ask the guard for something. `Err` says why it can't be done right now.
pub(crate) fn request(engine: &mut crate::Engine, command: Command) -> Result<(), String> {
    let stage = engine.state.tracking_guard.status.stage;
    match command {
        Command::Record if stage.is_calibrating() => return Err("A calibration is running".into()),
        Command::Record => {}
        Command::Calibrate if stage.is_calibrating() => return Err("A calibration is already running".into()),
        Command::Finish if !stage.is_calibrating() => return Err("No calibration is running".into()),
        Command::Calibrate | Command::Finish | Command::Cancel => {}
    }
    if matches!(command, Command::Record | Command::Calibrate) {
        // Say why not here: the guard itself just does nothing without Monado.
        probe()?;
    }
    engine.guard.command = Some(command);
    Ok(())
}

/// Play one device's recording always, never, or as the guard decides, for
/// the rest of this sleep. `Err` says why not.
pub(crate) fn set_device_mode(engine: &mut crate::Engine, serial: String, mode: DeviceMode) -> Result<(), String> {
    if !engine.config.tracking_guard.enabled {
        return Err("The tracking guard is switched off".into());
    }
    if engine.state.sleep_phase != SleepPhase::Sleep {
        return Err("Sleep mode is off: a device's mode lasts for one sleep".into());
    }
    engine.guard.modes.push((serial, mode));
    Ok(())
}

/// Whether there is a running Monado that can override poses (without
/// connecting to it).
fn probe() -> Result<(), String> {
    let (lib, _) = crate::display_gain::open_libmonado()?;
    // SAFETY: only looked up, never called.
    if unsafe { lib.get::<SetOverrideFn>(OVERRIDE_SYMBOL.as_bytes()) }.is_err() {
        return Err(format!("This Monado has no {OVERRIDE_SYMBOL} (needs the NemuriXR Monado build)"));
    }
    if !crate::overlay_launcher::monado_present() {
        return Err("Monado isn't running".into());
    }
    Ok(())
}

/// The engine's guard thread.
pub fn spawn(engine: Shared) {
    let run = move || {
        let mut guard = Guard::default();
        let mut session: Option<Session> = None;
        // When a connection last failed, how long to wait for the next try,
        // and why there is none.
        let mut failed: Option<Instant> = None;
        let mut retry_in = RECONNECT;
        let mut problem: Option<String> = None;
        let origin = Instant::now();
        let mut last_stage = Stage::Off;
        let mut published = Instant::now();
        let mut stage_error: Option<String> = None;
        publish_recordings(&engine);
        loop {
            let started = Instant::now();
            let (cfg, asleep, command, user_active, modes, recording_actions) = {
                let mut g = engine.lock().unwrap();
                let active = g.state.alarm_active || g.guard.active_at.is_some_and(|t| t.elapsed() < ACTIVE_FOR);
                let modes = std::mem::take(&mut g.guard.modes);
                let actions = std::mem::take(&mut g.guard.recording_actions);
                (g.config.tracking_guard.clone(), g.state.sleep_phase == SleepPhase::Sleep, g.guard.command.take(), active, modes, actions)
            };
            let changes_files = recording_actions.iter().any(|a| !matches!(a, RecordingAction::Play { .. } | RecordingAction::Stop));
            for action in recording_actions {
                let result = run_recording_action(&mut guard, &cfg, action);
                let text = result.unwrap_or_else(|e| e);
                log::info!("tracking guard: {text}");
                engine.lock().unwrap().notify(Category::TrackingGuard, format!("Tracking guard: {text}"));
            }
            if changes_files {
                publish_recordings(&engine);
            }
            for (serial, mode) in &modes {
                let recorded = guard.recording().is_some_and(|r| r.tracks.iter().any(|t| &t.serial == serial));
                log::info!(
                    "tracking guard: {serial} set to {mode:?}{}",
                    if recorded { "" } else { " (it has no part in the recording, nothing to play)" }
                );
                guard.set_mode(serial, *mode);
            }
            let wanted = (cfg.enabled && asleep) || command.is_some() || guard.wants() != Pace::Idle || guard.stage() != Stage::Off;

            // A connection for as long as there is something to do with it.
            if !wanted {
                session = None;
                failed = None;
                retry_in = RECONNECT;
                problem = None;
            } else if session.is_none() && failed.is_none_or(|t| t.elapsed() >= retry_in) {
                match Session::open() {
                    Ok(s) => {
                        log::info!("tracking guard: connected to Monado, {} devices", s.slots.len());
                        session = Some(s);
                        failed = None;
                        retry_in = RECONNECT;
                        problem = None;
                    }
                    Err((_, why)) => {
                        if problem.as_deref() != Some(why.as_str()) {
                            log::info!("tracking guard: nothing to do, {why}");
                        }
                        problem = Some(why);
                        // A Monado that keeps saying no is asked less and less often.
                        if failed.is_some() {
                            retry_in = (retry_in * 2).min(RECONNECT_MAX);
                        }
                        failed = Some(Instant::now());
                    }
                }
            }

            let mut devices = Vec::new();
            let mut stage = None;
            if guard.wants() != Pace::Idle || command.is_some() {
                if let Some(s) = session.as_mut() {
                    stage = s.stage();
                    match s.read() {
                        Ok(d) => devices = d,
                        Err(e) => {
                            log::warn!("tracking guard: lost Monado ({e})");
                            session = None;
                            failed = Some(Instant::now());
                        }
                    }
                }
            }

            let input = Input {
                now: origin.elapsed().as_secs_f64(),
                unix_now: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
                asleep,
                available: session.is_some(),
                devices: &devices,
                stage,
                user_active,
                command,
            };
            let out = guard.tick(&cfg, &input);

            if let Some(s) = session.as_ref() {
                let mut broken = false;
                for (serial, pose) in &out.overrides {
                    if let Err(e) = s.set(serial, pose) {
                        log::warn!("tracking guard: {e}");
                        broken = true;
                        break;
                    }
                }
                for serial in &out.release {
                    s.clear(serial);
                }
                if let Some(at) = &out.stage {
                    move_playspace(s, at, &mut stage_error);
                }
                if broken {
                    // Monado gives the devices back by itself within a second.
                    session = None;
                    failed = Some(Instant::now());
                }
            }

            if let (Some(cue), true) = (out.cue, cfg.sound) {
                let kind = match cue {
                    Cue::Start => "guard_start",
                    Cue::Done => "guard_done",
                };
                crate::sound::play_bundled(kind, cfg.volume());
            }

            let label = |serial: &str| match guard.recording().and_then(|r| r.tracks.iter().find(|t| t.serial == serial)) {
                Some(t) => format!("{} {serial} ({})", t.kind.label(), t.group.label().to_lowercase()),
                None => serial.to_string(),
            };
            for event in &out.events {
                match event {
                    Event::Recorded { devices: n, manual } => {
                        if *manual {
                            log::info!("tracking guard: recorded {n} devices, keeping it to play later");
                        } else {
                            log::info!("tracking guard: recorded {n} devices, watching them now");
                            engine.lock().unwrap().record(
                                Category::TrackingGuard,
                                Level::Info,
                                format!("Recorded {n} devices, watching them now"),
                            );
                        }
                        if let Some(rec) = guard.recording().cloned() {
                            for t in &rec.tracks {
                                let share = t.tracked_share.unwrap_or(1.0);
                                log::info!(
                                    "tracking guard:   {} {} ({}), tracked for {:.0} % of it",
                                    t.kind.label(),
                                    t.serial,
                                    t.group.label().to_lowercase(),
                                    share * 100.0
                                );
                            }
                            log_left_out(&rec.left_out);
                            let engine = engine.clone();
                            let (manual, cfg) = (*manual, cfg.clone());
                            std::thread::spawn(move || {
                                if manual {
                                    let text = match save_named(rec, &cfg) {
                                        Ok(name) => format!("Recording saved as “{name}”"),
                                        Err(e) => e,
                                    };
                                    log::info!("tracking guard: {text}");
                                    engine.lock().unwrap().notify(Category::TrackingGuard, format!("Tracking guard: {text}"));
                                } else {
                                    save_recording(&rec);
                                }
                                publish_recordings(&engine);
                            });
                        }
                    }
                    Event::NothingRecorded(seen) => {
                        log::info!("tracking guard: no device was tracked while recording, trying again in a while");
                        log_left_out(seen);
                    }
                    Event::Held(serial) => {
                        let text = format!("{} is away from its recording, playing it", label(serial));
                        log::info!("tracking guard: {text}");
                        let head = guard
                            .recording()
                            .is_some_and(|r| r.tracks.iter().any(|t| &t.serial == serial && t.group == Group::Head));
                        let mut g = engine.lock().unwrap();
                        g.record(Category::TrackingGuard, Level::Info, text);
                        if head {
                            g.toast("Tracking guard: the game sees your head where you fell asleep. Move quickly or press a button to take it back".into());
                        }
                    }
                    Event::Returned(serial) => {
                        let text = format!("{} is back in range, tracking again", label(serial));
                        log::info!("tracking guard: {text}");
                        engine.lock().unwrap().record(Category::TrackingGuard, Level::Info, text);
                    }
                    Event::Released(released) => {
                        let text = match released {
                            Some(serial) => format!("{} moved fast, every device tracks again", label(serial)),
                            None => "Input from you, every device tracks again".to_string(),
                        };
                        log::info!("tracking guard: {text}");
                        engine.lock().unwrap().record(Category::TrackingGuard, Level::Info, text);
                    }
                    Event::Replaying { anchor, playspace } => {
                        match anchor {
                            Some((serial, metres, degrees)) => log::info!(
                                "tracking guard: replay carried onto where you lie now by {serial}: moved {metres:.2} m, turned {degrees:.0}°"
                            ),
                            None => log::info!("tracking guard: replay plays where it was recorded, none of its devices is tracked now"),
                        }
                        if *playspace {
                            log::info!("tracking guard: the replay moves the playspace the way it was moved while recording");
                        }
                    }
                    Event::Calibrated(result) => {
                        let mut g = engine.lock().unwrap();
                        let mut config = g.config.clone();
                        // A position of its own (the closest one again, or a
                        // new one), or the general limits.
                        let what = config.tracking_guard.apply_calibration(result);
                        g.apply_config(config);
                        g.state.tracking_guard.calibration_seq += 1;
                        log::info!("tracking guard: calibrated {what}, {}", describe(result));
                        g.notify(Category::TrackingGuard, format!("Tracking guard calibrated ({what}): {}", describe(result)));
                    }
                    Event::NothingCalibrated => {
                        log::info!("tracking guard: the calibration measured nothing");
                        engine
                            .lock()
                            .unwrap()
                            .notify(Category::TrackingGuard, "Tracking guard: nothing was measured. Keep moving for a few seconds before you stop the calibration");
                    }
                    Event::CalibrationAbandoned => {
                        log::info!("tracking guard: the calibration was never stopped, nothing is kept");
                        engine.lock().unwrap().notify(Category::TrackingGuard, "Tracking guard: the calibration ran for 10 minutes without being stopped, nothing was saved");
                    }
                }
            }

            // For the UIs: at once when the stage changes, else a few times a second.
            let stage = guard.stage();
            if stage != last_stage || published.elapsed() >= IDLE {
                if stage != last_stage {
                    log::info!("tracking guard: {last_stage:?} -> {stage:?}");
                }
                last_stage = stage;
                published = Instant::now();
                let status = guard.status(&cfg, input.now);
                let mut g = engine.lock().unwrap();
                let shown = &mut g.state.tracking_guard;
                if shown.status != status {
                    shown.status = status;
                }
                // Only a problem while there is something it keeps from happening.
                let p = problem.clone().filter(|_| wanted).map(|p| {
                    let mut c = p.chars();
                    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
                });
                if shown.problem != p {
                    shown.problem = p;
                }
            }

            let period = match guard.wants() {
                Pace::Fast => FAST,
                Pace::Slow => SLOW,
                Pace::Idle => IDLE,
            };
            let next = started + period;
            while guard.moves_playspace() {
                let left = next.saturating_duration_since(Instant::now());
                let Some(s) = session.as_ref().filter(|_| !left.is_zero()) else { break };
                std::thread::sleep(STAGE_STEP.min(left));
                if let Some(at) = guard.playspace(origin.elapsed().as_secs_f64(), s.stage()) {
                    move_playspace(s, &at, &mut stage_error);
                }
            }
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("tracking-guard".into()).spawn(run) {
        log::error!("tracking guard: couldn't start its thread: {e}");
    }
}

/// The devices and whether their poses can be overridden (Settings page).
#[tauri::command]
pub async fn tracking_guard_overview(engine: tauri::State<'_, Shared>) -> Result<Overview, String> {
    let cfg = engine.lock().unwrap().config.tracking_guard.clone();
    tauri::async_runtime::spawn_blocking(move || overview(&cfg)).await.map_err(|e| e.to_string())
}

/// Record again, calibrate, or stop calibrating. `command` is "record",
/// "calibrate" or "cancel". Rejects with the reason when it can't be done.
#[tauri::command]
pub fn tracking_guard_command(engine: tauri::State<'_, Shared>, command: Command) -> Result<(), String> {
    request(&mut engine.lock().unwrap(), command)
}

/// Play one device's recording always, never, or as the guard decides
/// (`mode` is "always", "never" or "auto"), for the rest of this sleep.
#[tauri::command]
pub fn tracking_guard_device_mode(
    engine: tauri::State<'_, Shared>,
    serial: String,
    mode: DeviceMode,
) -> Result<(), String> {
    set_device_mode(&mut engine.lock().unwrap(), serial, mode)
}

/// Save, play, stop, rename or delete a recording (Settings page).
#[tauri::command]
pub fn tracking_guard_recording(engine: tauri::State<'_, Shared>, recording: RecordingAction) -> Result<(), String> {
    recording_request(&mut engine.lock().unwrap(), recording)
}

/// Play one of the guard's sounds at the configured volume (Settings page).
#[tauri::command]
pub fn tracking_guard_test_sound(engine: tauri::State<'_, Shared>) {
    let volume = engine.lock().unwrap().config.tracking_guard.volume();
    crate::sound::play_bundled("guard_start", volume);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the devices of the running Monado (read-only) and prints them:
    /// `cargo test live_guard_overview -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs a running Monado"]
    fn live_guard_overview() {
        let seen = overview(&TrackingGuardConfig::default());
        println!("support: {:?} ({:?})", seen.support, seen.detail);
        for d in &seen.devices {
            println!("{d:?}");
        }
        if let Ok(mut session) = Session::open() {
            for r in session.read().unwrap() {
                println!("{} {:?} tracked={} at {:?}", r.serial, r.kind, r.tracked, r.pose);
            }
        }
    }

    /// Holds the device whose serial is in `NEMURIXR_TEST_OVERRIDE` 20 cm above
    /// where it is for five seconds, then gives it back:
    /// `NEMURIXR_TEST_OVERRIDE=LHR-... cargo test live_override -- --ignored --nocapture`.
    #[test]
    #[ignore = "moves a real device's pose"]
    fn live_override() {
        let serial = std::env::var("NEMURIXR_TEST_OVERRIDE").expect("set NEMURIXR_TEST_OVERRIDE to a serial");
        let mut session = Session::open().map_err(|(_, e)| e).unwrap();
        let real = session.read().unwrap().into_iter().find(|r| r.serial == serial).expect("no such device");
        let mut pose = real.pose;
        if pose.rot.iter().all(|v| *v == 0.0) {
            // Not tracked: Monado gives no orientation, and refuses a pose without one.
            pose.rot = [0.0, 0.0, 0.0, 1.0];
        }
        pose.pos[1] += 0.2;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            session.set(&serial, &pose).unwrap();
            std::thread::sleep(FAST);
        }
        session.clear(&serial);
        println!("held {serial} at {pose:?} for 5 s (it really was at {:?})", real.pose);
    }

    /// A whole guard run against the running Monado, for a device that lies
    /// still, with short timings. The device in `NEMURIXR_TEST_OVERRIDE` is
    /// recorded as if it lay 30 cm higher than it does, so once the recording
    /// is made it is "away": the guard plays the recording (an app sees the
    /// device rise 30 cm), a faked fast movement gives it back, and lying
    /// still again it is played again. Takes about half a minute:
    /// `NEMURIXR_TEST_OVERRIDE=LHR-... cargo test live_guard_run -- --ignored --nocapture`.
    #[test]
    #[ignore = "moves a real device's pose"]
    fn live_guard_run() {
        let serial = std::env::var("NEMURIXR_TEST_OVERRIDE").expect("set NEMURIXR_TEST_OVERRIDE to a serial");
        let mut session = Session::open().map_err(|(_, e)| e).unwrap();
        let cfg = TrackingGuardConfig {
            enabled: true,
            start_delay_secs: 0,
            settle_secs: 1,
            record_secs: 10,
            hold_after_secs: 2,
            ..TrackingGuardConfig::default()
        };
        let mut guard = Guard::default();
        let origin = Instant::now();
        let at = |origin: Instant| origin.elapsed().as_secs_f64();
        let mut recorded = false;
        let mut held_at: Option<f64> = None;
        let mut released = false;
        let mut held_again_at: Option<f64> = None;
        let mut pushed = 0.0f32;
        let mut stage = guard.stage();
        loop {
            let now = at(origin);
            let mut devices = session.read().unwrap();
            let device = devices.iter_mut().find(|r| r.serial == serial).expect("no such device");
            assert!(device.tracked, "{serial} is not tracked");
            if !recorded {
                device.pose.pos[1] += 0.3;
            }
            // Four seconds into the first hold: 60 cm/s sideways for 0.6 s.
            if let (Some(t), false) = (held_at, released) {
                if now > t + 4.0 {
                    pushed += 0.6 * FAST.as_secs_f32();
                }
            }
            device.pose.pos[0] += pushed;
            let input = Input {
                now,
                unix_now: 0,
                asleep: true,
                available: true,
                devices: &devices,
                stage: None,
                user_active: false,
                command: None,
            };
            let out = guard.tick(&cfg, &input);
            for (s, pose) in &out.overrides {
                session.set(s, pose).unwrap();
            }
            for s in &out.release {
                session.clear(s);
            }
            if guard.stage() != stage {
                stage = guard.stage();
                println!("{now:6.2} s  stage {stage:?}");
            }
            if let Some(cue) = out.cue {
                println!("{now:6.2} s  cue {cue:?}");
            }
            for event in &out.events {
                println!("{now:6.2} s  {event:?}");
                match event {
                    Event::Recorded { .. } => recorded = true,
                    Event::Held(_) if held_at.is_none() => held_at = Some(now),
                    Event::Held(_) => held_again_at = Some(now),
                    Event::Released(_) => released = true,
                    _ => {}
                }
            }
            if held_again_at.is_some_and(|t| now > t + 3.0) {
                break;
            }
            assert!(now < 60.0, "the run did not finish: recorded {recorded}, held {held_at:?}, released {released}");
            std::thread::sleep(match guard.wants() {
                Pace::Fast => FAST,
                Pace::Slow => SLOW,
                Pace::Idle => IDLE,
            });
        }
        session.clear(&serial);
    }
}
