// IPC between the desktop app's engine (server) and the in-headset overlay
// (client).
//
// Transport: a Unix domain socket carrying newline-delimited JSON. Each request
// gets exactly one response on the same (persistent) connection, so the overlay
// can hold a connection open and poll `GetState` cheaply.
//
// Security model: the socket lives in `$XDG_RUNTIME_DIR` (a per-user 0700
// directory; there is no shared-`/tmp` fallback) with mode 0600, and every
// accepted connection is checked with `SO_PEERCRED`: the peer must run as our
// UID and pass the server's `authorize` check (the desktop app only admits the
// overlay process it launched itself). Line length and the number of
// concurrent connections are capped so a misbehaving peer can't exhaust memory
// or threads.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::state::{SleepPhase, SleepPosition, SleepTrigger, State};

/// Longest request/response line accepted, in bytes (a full config with
/// profiles and OSC lists is a few tens of KiB; this leaves ample headroom).
pub const MAX_LINE: usize = 1024 * 1024;
/// Most connections the server serves at once (the overlay uses one).
pub const MAX_CONNECTIONS: usize = 4;
/// An idle connection is dropped after this long (the overlay polls every 200 ms).
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Fetch the persisted config.
    GetConfig,
    /// Submit the overlay's edited copy of the config. The server only takes
    /// the fields the overlay is allowed to change (see
    /// `Config::merge_overlay_changes`); everything else is ignored.
    SetConfig { config: Config },
    /// Copy one of the server's stored night profiles into the live config.
    ApplyProfile { index: usize },
    /// Fetch the live runtime state.
    GetState,
    /// Command the sleep phase (Awake / Prepare / Sleep). `trigger` says how it
    /// was initiated (default Manual) so auto-only automations can gate on it.
    SetPhase {
        phase: SleepPhase,
        #[serde(default)]
        trigger: SleepTrigger,
    },
    /// Report the current physical lying position (drives the sleeping-pose OSC).
    SetSleepingPosition { position: SleepPosition },
    /// Stop the currently-ringing wake-up alarm.
    StopAlarm,
    /// Set brightness / fan / color temperature from the quick controls. The
    /// server rejects values outside the ranges in `State::quick`.
    SetQuick { values: QuickSet },
    /// Tracking guard: make a new recording, start or stop a calibration.
    TrackingGuard { command: crate::tracking_guard::Command },
    /// Tracking guard: play one device's recording always, never, or as the
    /// guard decides, for the rest of this sleep.
    TrackingGuardDevice { serial: String, mode: crate::tracking_guard::DeviceMode },
    /// Tracking guard: save, play, stop, rename or delete a recording.
    TrackingGuardRecording { recording: crate::tracking_guard::RecordingAction },
    /// The user pressed a button in the headset: they are awake, the tracking
    /// guard gives every device back.
    UserActive,
}

/// A quick-controls change: each `None` channel is left as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickSet {
    /// Panel brightness %.
    pub brightness: Option<u8>,
    /// Fan speed % (Bigscreen Beyond only).
    pub fan: Option<u8>,
    /// Display color temperature, Kelvin.
    pub color_temperature: Option<u32>,
}

impl QuickSet {
    /// Fold a newer change into this one (newer channels win).
    pub fn merge(&mut self, newer: QuickSet) {
        self.brightness = newer.brightness.or(self.brightness);
        self.fan = newer.fan.or(self.fan);
        self.color_temperature = newer.color_temperature.or(self.color_temperature);
    }

    pub fn is_empty(&self) -> bool {
        self.brightness.is_none() && self.fan.is_none() && self.color_temperature.is_none()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Response {
    Config { config: Config },
    State { state: State },
    Ok,
    Error { message: String },
}

/// The kernel-reported identity of a connected peer (`SO_PEERCRED`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// `$XDG_RUNTIME_DIR`, or an error if it isn't set. There is deliberately no
/// fallback to a shared directory such as `/tmp`.
fn runtime_dir() -> Result<String> {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.is_empty() => Ok(dir),
        _ => bail!("XDG_RUNTIME_DIR is not set; NemuriXR needs a per-user runtime directory for its control socket"),
    }
}

/// `$XDG_RUNTIME_DIR/nemurixr.sock`. Errors if `XDG_RUNTIME_DIR` is unset.
pub fn socket_path() -> Result<String> {
    Ok(format!("{}/nemurixr.sock", runtime_dir()?))
}

fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

/// The runtime dir must be ours and not writable by anyone else, or another
/// user could swap the socket out from under us.
fn check_runtime_dir(dir: &str) -> Result<()> {
    let md = std::fs::metadata(dir).with_context(|| format!("XDG_RUNTIME_DIR {dir}"))?;
    if !md.is_dir() {
        bail!("XDG_RUNTIME_DIR {dir} is not a directory");
    }
    if md.uid() != euid() {
        bail!("XDG_RUNTIME_DIR {dir} is not owned by the current user");
    }
    if md.mode() & 0o022 != 0 {
        bail!("XDG_RUNTIME_DIR {dir} is writable by other users");
    }
    Ok(())
}

/// Read the peer's credentials from a connected Unix socket.
pub fn peer_cred(stream: &UnixStream) -> io::Result<PeerCred> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred`/`len` are valid for writes and sized for SO_PEERCRED.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other("short SO_PEERCRED result"));
    }
    Ok(PeerCred { pid: cred.pid, uid: cred.uid, gid: cred.gid })
}

/// Decrements the live-connection count when a connection thread ends.
struct ConnSlot(Arc<AtomicUsize>);

impl ConnSlot {
    fn take(count: &Arc<AtomicUsize>) -> Option<Self> {
        let mut cur = count.load(Ordering::SeqCst);
        loop {
            if cur >= MAX_CONNECTIONS {
                return None;
            }
            match count.compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return Some(ConnSlot(count.clone())),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Start the IPC server on a background thread. Returns once the listener is
/// bound.
///
/// Every connection must come from a process with our effective UID **and**
/// pass `authorize` (called with the peer's `SO_PEERCRED`); anything else is
/// closed without being read. `handler` answers each request.
pub fn serve<F, A>(handler: F, authorize: A) -> Result<()>
where
    F: Fn(Request) -> Response + Send + Sync + 'static,
    A: Fn(&PeerCred) -> bool + Send + Sync + 'static,
{
    let dir = runtime_dir()?;
    check_runtime_dir(&dir)?;
    let path = format!("{dir}/nemurixr.sock");
    // Bind under a private temporary name, restrict it to 0600, then rename it
    // into place (atomically replacing a stale socket from a previous run), so
    // the public name never refers to a socket with looser permissions.
    let tmp = format!("{dir}/.nemurixr.sock.{}", std::process::id());
    let _ = std::fs::remove_file(&tmp);
    let listener = UnixListener::bind(&tmp).with_context(|| format!("bind {tmp}"))?;
    let finish = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = finish {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("install socket at {path}"));
    }
    log::info!("IPC server listening on {path}");

    let handler = Arc::new(handler);
    let authorize = Arc::new(authorize);
    let live = Arc::new(AtomicUsize::new(0));
    let me = euid();
    std::thread::spawn(move || {
        // A rejected client usually retries every second; warn once per pid.
        let mut last_rejected: Option<i32> = None;
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("IPC accept error: {e}");
                    continue;
                }
            };
            let peer = match peer_cred(&stream) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!("IPC: can't read peer credentials ({e}); closing");
                    continue;
                }
            };
            if peer.uid != me {
                log::warn!("IPC: rejected connection from uid {} (pid {})", peer.uid, peer.pid);
                continue;
            }
            if !authorize(&peer) {
                if last_rejected != Some(peer.pid) {
                    log::warn!("IPC: rejected connection from pid {} (not the overlay this app launched)", peer.pid);
                    last_rejected = Some(peer.pid);
                }
                continue;
            }
            let Some(slot) = ConnSlot::take(&live) else {
                log::warn!("IPC: too many connections; rejecting pid {}", peer.pid);
                continue;
            };
            let h = handler.clone();
            std::thread::spawn(move || {
                let _slot = slot;
                if let Err(e) = handle_conn(stream, h) {
                    log::debug!("IPC connection closed: {e}");
                }
            });
        }
    });
    Ok(())
}

/// Read one `\n`-terminated line of at most `MAX_LINE` bytes. `Ok(None)` at a
/// clean EOF; an error if the line is too long.
fn read_line_capped<R: BufRead>(reader: &mut R, buf: &mut Vec<u8>) -> Result<Option<()>> {
    buf.clear();
    let n = reader.by_ref().take(MAX_LINE as u64 + 1).read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') && buf.len() > MAX_LINE {
        bail!("line exceeds {MAX_LINE} bytes");
    }
    Ok(Some(()))
}

fn handle_conn<F>(stream: UnixStream, handler: Arc<F>) -> Result<()>
where
    F: Fn(Request) -> Response,
{
    stream.set_read_timeout(Some(IDLE_TIMEOUT))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    loop {
        let resp = match read_line_capped(&mut reader, &mut buf) {
            Ok(None) => return Ok(()),
            Ok(Some(())) => {
                let line = String::from_utf8_lossy(&buf);
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Request>(&line) {
                    Ok(req) => handler(req),
                    Err(e) => Response::Error { message: format!("bad request: {e}") },
                }
            }
            Err(e) => {
                // Too long: tell the peer, then drop the connection.
                let msg = Response::Error { message: format!("bad request: {e}") };
                let mut out = serde_json::to_string(&msg)?;
                out.push('\n');
                let _ = writer.write_all(out.as_bytes());
                return Err(e);
            }
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        writer.write_all(out.as_bytes())?;
        writer.flush()?;
    }
}

/// A blocking IPC client (used by the in-headset overlay).
pub struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    buf: Vec<u8>,
}

impl Client {
    /// Connect to the running desktop engine. Errors if it isn't running, if
    /// `XDG_RUNTIME_DIR` is unset, or if the socket isn't served by our own user.
    pub fn connect() -> Result<Self> {
        let stream = UnixStream::connect(socket_path()?)?;
        let peer = peer_cred(&stream)?;
        if peer.uid != euid() {
            bail!("IPC socket is served by uid {}, not us; refusing to talk to it", peer.uid);
        }
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader, buf: Vec::new() })
    }

    pub fn request(&mut self, req: &Request) -> Result<Response> {
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        self.stream.write_all(line.as_bytes())?;
        self.stream.flush()?;
        if read_line_capped(&mut self.reader, &mut self.buf)?.is_none() {
            bail!("server closed the connection");
        }
        Ok(serde_json::from_slice(&self.buf)?)
    }

    fn expect_ok(&mut self, req: &Request) -> Result<()> {
        match self.request(req)? {
            Response::Ok => Ok(()),
            Response::Error { message } => bail!(message),
            _ => bail!("unexpected response"),
        }
    }

    pub fn get_config(&mut self) -> Result<Config> {
        match self.request(&Request::GetConfig)? {
            Response::Config { config } => Ok(config),
            Response::Error { message } => bail!(message),
            _ => bail!("unexpected response"),
        }
    }

    pub fn set_config(&mut self, config: Config) -> Result<()> {
        self.expect_ok(&Request::SetConfig { config })
    }

    pub fn apply_profile(&mut self, index: usize) -> Result<()> {
        self.expect_ok(&Request::ApplyProfile { index })
    }

    pub fn get_state(&mut self) -> Result<State> {
        match self.request(&Request::GetState)? {
            Response::State { state } => Ok(state),
            Response::Error { message } => bail!(message),
            _ => bail!("unexpected response"),
        }
    }

    pub fn set_phase(&mut self, phase: SleepPhase, trigger: SleepTrigger) -> Result<()> {
        self.expect_ok(&Request::SetPhase { phase, trigger })
    }

    pub fn set_sleeping_position(&mut self, position: SleepPosition) -> Result<()> {
        self.expect_ok(&Request::SetSleepingPosition { position })
    }

    pub fn stop_alarm(&mut self) -> Result<()> {
        self.expect_ok(&Request::StopAlarm)
    }

    /// Tracking guard: record again, calibrate, or stop calibrating. The outer
    /// error is a broken connection; the inner one the server saying why not.
    pub fn tracking_guard(&mut self, command: crate::tracking_guard::Command) -> Result<std::result::Result<(), String>> {
        match self.request(&Request::TrackingGuard { command })? {
            Response::Ok => Ok(Ok(())),
            Response::Error { message } => Ok(Err(message)),
            _ => bail!("unexpected response"),
        }
    }

    /// Tracking guard: set one device's mode (see `Request::TrackingGuardDevice`).
    pub fn tracking_guard_device(
        &mut self,
        serial: String,
        mode: crate::tracking_guard::DeviceMode,
    ) -> Result<std::result::Result<(), String>> {
        match self.request(&Request::TrackingGuardDevice { serial, mode })? {
            Response::Ok => Ok(Ok(())),
            Response::Error { message } => Ok(Err(message)),
            _ => bail!("unexpected response"),
        }
    }

    /// Tracking guard: do something with a recording (see `Request::TrackingGuardRecording`).
    pub fn tracking_guard_recording(
        &mut self,
        recording: crate::tracking_guard::RecordingAction,
    ) -> Result<std::result::Result<(), String>> {
        match self.request(&Request::TrackingGuardRecording { recording })? {
            Response::Ok => Ok(Ok(())),
            Response::Error { message } => Ok(Err(message)),
            _ => bail!("unexpected response"),
        }
    }

    /// Tell the engine the user is doing something on purpose (see `Request::UserActive`).
    pub fn user_active(&mut self) -> Result<()> {
        self.expect_ok(&Request::UserActive)
    }

    /// Send a quick-controls change. The outer error is a broken connection;
    /// the inner one the server refusing the values (the link stays usable).
    pub fn set_quick(&mut self, values: QuickSet) -> Result<std::result::Result<(), String>> {
        match self.request(&Request::SetQuick { values })? {
            Response::Ok => Ok(Ok(())),
            Response::Error { message } => Ok(Err(message)),
            _ => bail!("unexpected response"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_line_length() {
        let mut buf = Vec::new();
        let ok = b"{\"op\":\"get_state\"}\n".to_vec();
        let mut r = BufReader::new(&ok[..]);
        assert!(read_line_capped(&mut r, &mut buf).unwrap().is_some());
        assert!(read_line_capped(&mut r, &mut buf).unwrap().is_none());

        let mut huge = vec![b'x'; MAX_LINE + 10];
        huge.push(b'\n');
        let mut r = BufReader::new(&huge[..]);
        assert!(read_line_capped(&mut r, &mut buf).is_err());
    }

    #[test]
    fn connection_slots_are_capped_and_released() {
        let live = Arc::new(AtomicUsize::new(0));
        let slots: Vec<_> = (0..MAX_CONNECTIONS).map(|_| ConnSlot::take(&live).unwrap()).collect();
        assert!(ConnSlot::take(&live).is_none());
        drop(slots);
        assert_eq!(live.load(Ordering::SeqCst), 0);
        assert!(ConnSlot::take(&live).is_some());
    }

    #[test]
    fn quick_set_wire_format_and_merge() {
        let req: Request = serde_json::from_str(r#"{"op":"set_quick","values":{"fan":55}}"#).unwrap();
        let Request::SetQuick { values } = req else { panic!("wrong variant") };
        assert_eq!(values, QuickSet { fan: Some(55), ..Default::default() });
        // Out-of-type values don't even parse.
        assert!(serde_json::from_str::<Request>(r#"{"op":"set_quick","values":{"brightness":300}}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"op":"set_quick","values":{"fan":-1}}"#).is_err());

        let mut a = QuickSet { brightness: Some(50), fan: Some(60), color_temperature: None };
        a.merge(QuickSet { brightness: Some(70), fan: None, color_temperature: Some(3000) });
        assert_eq!(a, QuickSet { brightness: Some(70), fan: Some(60), color_temperature: Some(3000) });
        assert!(QuickSet::default().is_empty() && !a.is_empty());
    }

    #[test]
    fn tracking_guard_wire_format() {
        let req: Request = serde_json::from_str(r#"{"op":"tracking_guard","command":"calibrate"}"#).unwrap();
        assert!(matches!(req, Request::TrackingGuard { command: crate::tracking_guard::Command::Calibrate }));
        assert!(serde_json::from_str::<Request>(r#"{"op":"tracking_guard","command":"explode"}"#).is_err());
        assert!(matches!(serde_json::from_str::<Request>(r#"{"op":"user_active"}"#).unwrap(), Request::UserActive));
        let req: Request =
            serde_json::from_str(r#"{"op":"tracking_guard_device","serial":"LHR-1","mode":"always"}"#).unwrap();
        assert!(matches!(
            req,
            Request::TrackingGuardDevice { serial, mode: crate::tracking_guard::DeviceMode::Always } if serial == "LHR-1"
        ));
        let req: Request =
            serde_json::from_str(r#"{"op":"tracking_guard_recording","recording":{"action":"play","id":"saved-1"}}"#).unwrap();
        assert!(matches!(
            req,
            Request::TrackingGuardRecording { recording: crate::tracking_guard::RecordingAction::Play { id } } if id == "saved-1"
        ));
    }

    #[test]
    fn peer_cred_reports_ourselves() {
        let (a, _b) = UnixStream::pair().unwrap();
        let p = peer_cred(&a).unwrap();
        assert_eq!(p.uid, euid());
        assert_eq!(p.pid, std::process::id() as i32);
    }
}
