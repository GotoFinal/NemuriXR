// Display color temperature through the NemuriXR Monado build's compositor RGB
// gain (libmonado API 1.13):
//
//   mnd_result_t mnd_root_set_display_color_gain(mnd_root_t *root, float r, float g, float b);
//   mnd_result_t mnd_root_get_display_color_gain(mnd_root_t *root, float *r, float *g, float *b);
//
// The `libmonado` crate doesn't know these and keeps its `mnd_root_t*`
// private, so this module loads the same libmonado.so itself (resolved exactly
// like `libmonado::Monado::auto_connect`: `LIBMONADO_PATH`, else the active
// OpenXR runtime JSON's `MND_libmonado_path`), looks the symbols up at runtime
// and keeps its own root (`mnd_root_create` / `mnd_root_destroy`). A stock
// Monado lacks the symbols: `Unsupported`, and nothing else is affected.
//
// `DisplayGain` holds the wanted temperature. `set()` applies it right away
// when connected; `poll()` (every couple of seconds, from `quick`) reconnects
// after Monado (re)starts. Monado keeps the gain over a restart now, so on a
// new connection what it has is looked at first (`on_connect`): a tint it
// kept, set here or by anything else (`monado-ctl --color-temp`), stays and is
// taken over as the wanted temperature. Ours is written when it was changed
// while Monado was away, or when Monado has no tint (one that doesn't keep the
// gain comes back with 1,1,1).
use std::ffi::{c_void, OsString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use libloading::Library;
use nemurixr_core::color_temperature::{clamp_kelvin, kelvin_to_f32_gains, MAX_KELVIN, MIN_KELVIN, NEUTRAL_KELVIN};
use nemurixr_core::state::ColorTempStatus;
use serde::Deserialize;

type MndRoot = *mut c_void;
/// `mnd_result_t`: 0 = success, negative = error.
type MndResult = i32;
const MND_SUCCESS: MndResult = 0;
/// The service's compositor can't apply a gain (the connection is fine).
const MND_ERROR_UNSUPPORTED_OPERATION: MndResult = -8;
type ApiVersionFn = unsafe extern "C" fn(*mut u32, *mut u32, *mut u32);
type RootCreateFn = unsafe extern "C" fn(*mut MndRoot) -> MndResult;
type RootDestroyFn = unsafe extern "C" fn(*mut MndRoot);
type SetGainFn = unsafe extern "C" fn(MndRoot, f32, f32, f32) -> MndResult;
type GetGainFn = unsafe extern "C" fn(MndRoot, *mut f32, *mut f32, *mut f32) -> MndResult;

pub const SET_SYMBOL: &str = "mnd_root_set_display_color_gain";
pub const GET_SYMBOL: &str = "mnd_root_get_display_color_gain";

// --- locating libmonado (mirrors libmonado-rs 1.6.0 `auto_connect`) ---------------

/// Where libmonado comes from: the `LIBMONADO_PATH` file, or a runtime JSON's
/// `MND_libmonado_path` (as written, plus the JSON's path to resolve it by).
#[derive(Clone, PartialEq, Eq, Debug)]
enum LibSpec {
    Env(PathBuf),
    Runtime { lib: PathBuf, json: PathBuf },
}

#[derive(Deserialize)]
struct RuntimeJson {
    runtime: RuntimeInfo,
}
#[derive(Deserialize)]
struct RuntimeInfo {
    // Required like in the crate (a JSON without it isn't taken).
    #[serde(rename = "library_path")]
    _library_path: PathBuf,
    #[serde(rename = "MND_libmonado_path")]
    libmonado_path: Option<PathBuf>,
}

fn lib_spec() -> Result<LibSpec, String> {
    if let Some(p) = std::env::var_os("LIBMONADO_PATH") {
        return match std::fs::metadata(&p) {
            Ok(md) if md.is_file() => Ok(LibSpec::Env(PathBuf::from(p))),
            _ => Err("LIBMONADO_PATH does not point to a valid file".into()),
        };
    }
    // Same candidates and order as the crate: XR_RUNTIME_JSON, then the XDG
    // config files (in the crate's reversed order), first one that parses.
    let env_json = std::env::var_os("XR_RUNTIME_JSON").map(PathBuf::from);
    let xdg_jsons = xdg::BaseDirectories::new()
        .ok()
        .into_iter()
        .flat_map(|b| b.find_config_files("openxr/1/active_runtime.json"))
        .rev();
    let found = env_json.into_iter().chain(xdg_jsons).find_map(|p| {
        let rt = serde_json::from_str::<RuntimeJson>(&std::fs::read_to_string(&p).ok()?).ok()?;
        Some((rt, p))
    });
    let Some((rt, json)) = found else {
        return Err("couldn't find the active OpenXR runtime JSON".into());
    };
    let Some(lib) = rt.runtime.libmonado_path else {
        return Err("the active runtime JSON has no MND_libmonado_path (not Monado?)".into());
    };
    Ok(LibSpec::Runtime { lib, json })
}

/// Load the library `spec` names. A path with directories is relative to the
/// runtime JSON's real location; a bare file name goes through the system
/// library search first (what the crate resolves via `dlopen`), then falls
/// back to the JSON's directory.
fn load(spec: &LibSpec) -> Result<(Library, PathBuf), String> {
    let open = |p: &Path| -> Result<Library, String> {
        // SAFETY: loading libmonado runs its (trivial) initialisers only.
        unsafe { Library::new(p) }.map_err(|e| format!("can't load {}: {e}", p.display()))
    };
    match spec {
        LibSpec::Env(p) => Ok((open(p)?, p.clone())),
        LibSpec::Runtime { lib, json } => {
            let mut dir = std::fs::canonicalize(json).map_err(|e| format!("can't resolve {}: {e}", json.display()))?;
            dir.pop();
            let relative = dir.join(lib);
            if lib.components().count() > 1 {
                return Ok((open(&relative)?, relative));
            }
            let bare: OsString = lib.clone().into_os_string();
            // SAFETY: as above.
            match unsafe { Library::new(&bare) } {
                Ok(l) => Ok((l, lib.clone())),
                Err(_) => Ok((open(&relative)?, relative)),
            }
        }
    }
}

/// The active runtime's libmonado, loaded (and where it was found), for the
/// other modules that call it directly (`device_power`).
pub(crate) fn open_libmonado() -> Result<(Library, PathBuf), String> {
    load(&lib_spec()?)
}

/// libmonado's entry points we use. The fn pointers stay valid while `_lib`
/// is alive (it lives as long as this struct).
struct Api {
    _lib: Library,
    spec: LibSpec,
    path: PathBuf,
    version: (u32, u32, u32),
    create: RootCreateFn,
    destroy: RootDestroyFn,
    /// `None` on a stock Monado.
    gain: Option<(SetGainFn, GetGainFn)>,
}

impl Api {
    fn load(spec: LibSpec) -> Result<Self, String> {
        let (lib, path) = load(&spec)?;
        // SAFETY: the symbol types match libmonado's monado.h declarations.
        unsafe {
            let version_fn = *lib.get::<ApiVersionFn>(b"mnd_api_get_version\0").map_err(|e| e.to_string())?;
            let create = *lib.get::<RootCreateFn>(b"mnd_root_create\0").map_err(|e| e.to_string())?;
            let destroy = *lib.get::<RootDestroyFn>(b"mnd_root_destroy\0").map_err(|e| e.to_string())?;
            let set = lib.get::<SetGainFn>(SET_SYMBOL.as_bytes()).ok().map(|s| *s);
            let get = lib.get::<GetGainFn>(GET_SYMBOL.as_bytes()).ok().map(|s| *s);
            let (mut major, mut minor, mut patch) = (0, 0, 0);
            version_fn(&mut major, &mut minor, &mut patch);
            Ok(Api { _lib: lib, spec, path, version: (major, minor, patch), create, destroy, gain: set.zip(get) })
        }
    }
}

/// A libmonado connection (one `mnd_root_t`).
struct Root(MndRoot);
// SAFETY: only ever used under `DisplayGain`'s mutex.
unsafe impl Send for Root {}

// --- the applier --------------------------------------------------------------------

struct Inner {
    api: Option<Api>,
    /// Why there's no API, for the log (logged once per change).
    api_error: Option<String>,
    root: Option<Root>,
    /// The temperature we want on the display.
    desired: u32,
    /// What we last wrote successfully on the current connection (or found
    /// there on connecting).
    applied: Option<u32>,
    /// The wanted temperature was changed while there was no connection: it
    /// is newer than whatever Monado kept.
    changed_offline: bool,
    /// The connected service answered "unsupported operation" (libmonado has
    /// the API, the running compositor can't apply it).
    service_unsupported: bool,
    changed_at: Instant,
}

pub struct DisplayGain {
    inner: Mutex<Inner>,
}

impl Default for DisplayGain {
    fn default() -> Self {
        Self::new(NEUTRAL_KELVIN)
    }
}

impl DisplayGain {
    pub fn new(kelvin: u32) -> Self {
        DisplayGain {
            inner: Mutex::new(Inner {
                api: None,
                api_error: None,
                root: None,
                desired: clamp_kelvin(kelvin),
                applied: None,
                changed_offline: false,
                service_unsupported: false,
                changed_at: Instant::now(),
            }),
        }
    }

    /// The temperature we want (and, when connected, have) on the display.
    pub fn desired(&self) -> u32 {
        self.inner.lock().unwrap().desired
    }

    /// Unchanged for at least `quiet` (for persisting it without churn).
    pub fn settled(&self, quiet: Duration) -> bool {
        self.inner.lock().unwrap().changed_at.elapsed() >= quiet
    }

    /// The temperature saved by an earlier run, at startup: wanted, but what
    /// Monado kept goes before it.
    pub fn load(&self, kelvin: u32) {
        let mut g = self.inner.lock().unwrap();
        g.desired = clamp_kelvin(kelvin);
        g.changed_at = Instant::now();
    }

    /// Want `kelvin` (clamped to 1000–10000 K) without writing it yet.
    pub fn set_desired(&self, kelvin: u32) {
        let mut g = self.inner.lock().unwrap();
        let k = clamp_kelvin(kelvin);
        if g.desired != k && g.root.is_none() {
            g.changed_offline = true;
        }
        g.desired = k;
        g.changed_at = Instant::now();
    }

    /// Want `kelvin` and apply it now if connected (else on connect).
    pub fn set(&self, kelvin: u32) {
        let mut g = self.inner.lock().unwrap();
        let k = clamp_kelvin(kelvin);
        if g.desired != k {
            if g.root.is_none() {
                g.changed_offline = true;
            }
            g.desired = k;
            g.changed_at = Instant::now();
        }
        if g.applied != Some(k) {
            apply(&mut g);
        }
    }

    /// Write the wanted temperature again (e.g. after the headset was
    /// plugged in), connected or not.
    pub fn reapply(&self) {
        apply(&mut self.inner.lock().unwrap());
    }

    pub fn status(&self) -> ColorTempStatus {
        let g = self.inner.lock().unwrap();
        match &g.api {
            None => ColorTempStatus::NoMonado,
            Some(api) if api.gain.is_none() => ColorTempStatus::Unsupported,
            Some(_) if g.root.is_some() && g.service_unsupported => ColorTempStatus::Unsupported,
            Some(_) if g.root.is_some() => ColorTempStatus::Ready,
            Some(_) => ColorTempStatus::Waiting,
        }
    }

    /// Keep the connection up: (re)load libmonado while disconnected, connect
    /// when Monado runs, drop a dead connection. Returns true when it just
    /// (re)connected — the display then has the wanted temperature, written
    /// by us or kept by Monado.
    pub fn poll(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        if let Some(root) = &g.root {
            // Health check: a read fails once Monado has gone away.
            let (_, get) = g.api.as_ref().and_then(|a| a.gain).expect("connected implies the API");
            let (mut r, mut gr, mut b) = (0.0f32, 0.0f32, 0.0f32);
            // SAFETY: valid root + out pointers.
            let rc = unsafe { get(root.0, &mut r, &mut gr, &mut b) };
            if rc == MND_SUCCESS || rc == MND_ERROR_UNSUPPORTED_OPERATION {
                return false;
            }
            log::info!("color temperature: lost the Monado connection");
            disconnect(&mut g);
        }
        refresh_api(&mut g);
        let Some(api) = &g.api else { return false };
        // Only knock when the service is up (a failed connect makes libmonado
        // log an error every time).
        if api.gain.is_none() || !crate::overlay_launcher::monado_present() {
            return false;
        }
        let Some((_, get)) = api.gain else { return false };
        let mut root: MndRoot = std::ptr::null_mut();
        // SAFETY: `create` writes the new root into `root`.
        if unsafe { (api.create)(&mut root) } != MND_SUCCESS || root.is_null() {
            return false;
        }
        g.root = Some(Root(root));
        g.applied = None;
        g.service_unsupported = false;
        let (mut r, mut gr, mut b) = (0.0f32, 0.0f32, 0.0f32);
        // SAFETY: valid root + out pointers.
        let kept = (unsafe { get(root, &mut r, &mut gr, &mut b) } == MND_SUCCESS).then_some([r, gr, b]);
        match on_connect(g.desired, g.changed_offline, kept) {
            OnConnect::Apply => {
                log::info!("color temperature: connected to Monado; applying {} K", g.desired);
                apply(&mut g);
            }
            OnConnect::Keep => {
                log::info!("color temperature: connected to Monado; it kept {} K", g.desired);
                g.applied = Some(g.desired);
            }
            OnConnect::Adopt(k) => {
                log::info!("color temperature: connected to Monado; it kept {k} K, taking that over from {} K", g.desired);
                g.desired = k;
                g.applied = Some(k);
                g.changed_at = Instant::now();
            }
            OnConnect::Leave => {
                log::info!(
                    "color temperature: connected to Monado; it kept a gain of {r:.3}, {gr:.3}, {b:.3} that is no color temperature, left as it is until one is set here"
                );
                g.applied = Some(g.desired);
            }
        }
        g.changed_offline = false;
        g.root.is_some()
    }
}

impl Drop for DisplayGain {
    fn drop(&mut self) {
        disconnect(&mut self.inner.lock().unwrap());
    }
}

/// (Re)load libmonado if it isn't loaded or the runtime now points elsewhere.
/// Only called while disconnected.
fn refresh_api(g: &mut Inner) {
    let spec = match lib_spec() {
        Ok(s) => s,
        Err(e) => {
            g.api = None;
            if g.api_error.as_deref() != Some(e.as_str()) {
                log::info!("color temperature unavailable: {e}");
                g.api_error = Some(e);
            }
            return;
        }
    };
    if g.api.as_ref().is_some_and(|a| a.spec == spec) {
        return;
    }
    match Api::load(spec) {
        Ok(api) => {
            let (ma, mi, pa) = api.version;
            if api.gain.is_some() {
                log::info!("color temperature: {} (libmonado API {ma}.{mi}.{pa}) has the display color gain", api.path.display());
            } else {
                log::info!(
                    "color temperature unsupported: {} (libmonado API {ma}.{mi}.{pa}) has no {SET_SYMBOL} — needs the NemuriXR Monado build",
                    api.path.display()
                );
            }
            g.api_error = None;
            g.api = Some(api);
        }
        Err(e) => {
            g.api = None;
            if g.api_error.as_deref() != Some(e.as_str()) {
                log::warn!("color temperature unavailable: {e}");
                g.api_error = Some(e);
            }
        }
    }
}

fn apply(g: &mut Inner) {
    let (Some(api), Some(root)) = (&g.api, &g.root) else { return };
    let Some((set, _)) = api.gain else { return };
    let [r, gr, b] = kelvin_to_f32_gains(g.desired);
    // SAFETY: valid root; gains are within 0..1.
    let rc = unsafe { set(root.0, r, gr, b) };
    match rc {
        MND_SUCCESS => {
            g.applied = Some(g.desired);
            g.service_unsupported = false;
        }
        MND_ERROR_UNSUPPORTED_OPERATION => {
            if !g.service_unsupported {
                log::warn!("color temperature: the running Monado compositor can't apply a color gain");
            }
            g.service_unsupported = true;
        }
        rc => {
            log::warn!("color temperature: {SET_SYMBOL} failed ({rc}); reconnecting");
            disconnect(g);
        }
    }
}

/// What to do with the wanted temperature on a new connection.
#[derive(Debug, PartialEq, Eq)]
enum OnConnect {
    /// Write ours.
    Apply,
    /// Monado has ours already.
    Keep,
    /// Monado kept another temperature: that one is the wanted one now.
    Adopt(u32),
    /// Monado kept a gain that is no color temperature: don't touch it.
    Leave,
}

/// A gain channel this close to another is the same (Monado hands back what it was given).
const GAIN_TOLERANCE: f32 = 0.004;

fn same_gains(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= GAIN_TOLERANCE)
}

/// The temperature that gives these gains, if there is one.
fn gains_to_kelvin(gains: [f32; 3]) -> Option<u32> {
    let distance = |k: u32| -> f32 { kelvin_to_f32_gains(k).iter().zip(gains).map(|(x, y)| (x - y).powi(2)).sum() };
    let nearest = (MIN_KELVIN..=MAX_KELVIN).step_by(10).min_by(|a, b| distance(*a).total_cmp(&distance(*b)))?;
    same_gains(kelvin_to_f32_gains(nearest), gains).then_some(nearest)
}

/// `kept` is the gain Monado has when we connect (`None`: it didn't say).
fn on_connect(desired: u32, changed_offline: bool, kept: Option<[f32; 3]>) -> OnConnect {
    let Some(kept) = kept else { return OnConnect::Apply };
    if same_gains(kept, kelvin_to_f32_gains(desired)) {
        return OnConnect::Keep;
    }
    // Ours is newer, or Monado has nothing: it starts with no tint when it doesn't keep the gain.
    if changed_offline || same_gains(kept, [1.0; 3]) {
        return OnConnect::Apply;
    }
    match gains_to_kelvin(kept) {
        Some(k) => OnConnect::Adopt(k),
        None => OnConnect::Leave,
    }
}

fn disconnect(g: &mut Inner) {
    if let (Some(api), Some(mut root)) = (&g.api, g.root.take()) {
        // SAFETY: destroys the root we created (and nulls it).
        unsafe { (api.destroy)(&mut root.0) };
    }
    g.applied = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wanted_temperature_is_clamped_and_kept_without_monado() {
        let gain = DisplayGain::new(500);
        assert_eq!(gain.desired(), 1000);
        gain.set(20_000);
        assert_eq!(gain.desired(), 10_000);
        gain.set_desired(3000);
        assert_eq!(gain.desired(), 3000);
        // Never connected: nothing applied, status isn't Ready.
        assert_ne!(gain.status(), ColorTempStatus::Ready);
        assert!(gain.settled(Duration::ZERO));
        assert!(!gain.settled(Duration::from_secs(3600)));
    }

    #[test]
    fn what_monado_kept_goes_before_ours_on_connect() {
        let gains = kelvin_to_f32_gains;
        // Monado has what we want: nothing to write.
        assert_eq!(on_connect(3000, false, Some(gains(3000))), OnConnect::Keep);
        assert_eq!(on_connect(6600, false, Some([1.0; 3])), OnConnect::Keep);
        // It kept another temperature (set with monado-ctl, say): that one is taken over.
        assert_eq!(on_connect(6600, false, Some(gains(5000))), OnConnect::Adopt(5000));
        assert_eq!(on_connect(3000, false, Some(gains(2700))), OnConnect::Adopt(2700));
        // Unless ours was changed while Monado was away.
        assert_eq!(on_connect(3000, true, Some(gains(5000))), OnConnect::Apply);
        // No tint: a Monado that doesn't keep the gain, ours is written as before.
        assert_eq!(on_connect(3000, false, Some([1.0; 3])), OnConnect::Apply);
        // It didn't answer: as before.
        assert_eq!(on_connect(3000, false, None), OnConnect::Apply);
        // A gain that is no temperature is left alone.
        assert_eq!(on_connect(6600, false, Some([0.5, 1.0, 0.5])), OnConnect::Leave);
        // Every temperature the slider has comes back as itself.
        for k in (MIN_KELVIN..=MAX_KELVIN).step_by(100) {
            let found = gains_to_kelvin(gains(k)).unwrap();
            assert!(same_gains(gains(found), gains(k)), "{k} K came back as {found} K");
        }
    }

    #[test]
    fn a_change_without_monado_is_remembered_as_newer() {
        let gain = DisplayGain::new(6600);
        gain.load(3000);
        assert!(!gain.inner.lock().unwrap().changed_offline);
        gain.set_desired(3000);
        assert!(!gain.inner.lock().unwrap().changed_offline);
        gain.set(2700);
        assert!(gain.inner.lock().unwrap().changed_offline);
    }

    #[test]
    fn a_library_that_isnt_libmonado_is_rejected() {
        // libc has none of libmonado's required symbols: loading it fails
        // cleanly instead of crashing.
        let spec = LibSpec::Env(PathBuf::from("libc.so.6"));
        assert!(Api::load(spec).is_err());
    }

    /// Symbol detection against real builds, without connecting to anything:
    /// `NEMURIXR_TEST_LIBMONADO_STOCK=… NEMURIXR_TEST_LIBMONADO_FORK=… cargo
    /// test -- --ignored gain_symbols`.
    #[test]
    #[ignore]
    fn gain_symbols_are_found_only_in_the_fork() {
        for (var, has_gain) in [("NEMURIXR_TEST_LIBMONADO_STOCK", false), ("NEMURIXR_TEST_LIBMONADO_FORK", true)] {
            let Some(p) = std::env::var_os(var) else { continue };
            let api = Api::load(LibSpec::Env(PathBuf::from(&p))).unwrap();
            println!("{}: API {:?}, gain {}", api.path.display(), api.version, api.gain.is_some());
            assert_eq!(api.gain.is_some(), has_gain, "{var}");
            if has_gain {
                assert!(api.version >= (1, 13, 0));
            }
        }
    }

    #[test]
    fn runtime_json_resolution_mirrors_the_crate() {
        let dir = std::env::temp_dir().join(format!("nemurixr-gain-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let json = dir.join("active_runtime.json");
        std::fs::write(&json, r#"{"runtime":{"library_path":"libopenxr_monado.so"}}"#).unwrap();
        let rt: RuntimeJson = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert!(rt.runtime.libmonado_path.is_none());
        // A relative path with directories resolves next to the JSON.
        let spec = LibSpec::Runtime { lib: PathBuf::from("./nope/libmonado.so"), json: json.clone() };
        let err = load(&spec).err().unwrap();
        assert!(err.contains(&dir.canonicalize().unwrap().join("./nope/libmonado.so").display().to_string()), "{err}");
        // A JSON without library_path isn't taken.
        assert!(serde_json::from_str::<RuntimeJson>(r#"{"runtime":{"MND_libmonado_path":"x.so"}}"#).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
