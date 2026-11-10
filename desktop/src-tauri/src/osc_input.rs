// OSC input for scripts: avatar parameters VRChat sends.
//
// VRChat sends avatar parameters to its OSC output (UDP 9001 by default) — a
// port other OSC apps (VRCOSC, VRCFT, routers…) usually own. Instead of
// competing for it, NemuriXR advertises itself as an OSCQuery service, like
// those apps do, and VRChat sends to it *as well*:
//
//  - a UDP socket on a free port receives the OSC;
//  - a tiny HTTP server answers OSCQuery: `/?HOST_INFO` (send OSC to
//    127.0.0.1:<udp port>) and a namespace containing `/avatar/change` and
//    `/avatar/parameters`, which is what VRChat looks for in a receiver;
//  - mDNS announces `_oscjson._tcp` (HTTP port) and `_osc._udp` (UDP port).
//
// Both sockets listen on all interfaces (VRChat — under Proton — may reach the
// service through the LAN address mDNS announced), but every datagram and
// connection whose source isn't one of this machine's own addresses is
// dropped unread, so other hosts can't feed or probe it. (Linux drops inbound
// packets that claim a local source address, so that can't be spoofed.)
//
// VRChat's own OSCQuery server is browsed too: on discovery and ~1 s after
// every `/avatar/change`, `/avatar` is fetched for every parameter's type and
// value, and a script's `osc_get`/`param_script` read a parameter live
// (`/avatar/parameters/<name>`) when VRChat is reachable. Without OSCQuery
// (advertisement off) a fixed `port` can be fed by an OSC router instead.
//
// Every parameter seen (OSCQuery list, OSC input, script sends) also goes into
// the persistent `ParamCatalog` behind parameter fields' suggestions. When no
// script runs (so this input is off), `refresh_catalog` looks VRChat's
// OSCQuery up once to list the current avatar's parameters.
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use rosc::{OscPacket, OscType};
use serde::Serialize;

use nemurixr_core::scripting::OscInputConfig;
use nemurixr_scripting::catalog::ParamCatalog;
use nemurixr_scripting::oscquery;
use nemurixr_scripting::params::ParamStore;
use nemurixr_scripting::{Event, OscValue, ParamType};

const OSCJSON: &str = "_oscjson._tcp.local.";
const OSC_UDP: &str = "_osc._udp.local.";

/// Where events go (the script manager).
pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Clone, Debug, Default, Serialize)]
pub struct OscInputStatus {
    pub running: bool,
    pub udp_port: Option<u16>,
    pub http_port: Option<u16>,
    pub advertised: bool,
    /// VRChat's OSCQuery HTTP endpoint, once discovered.
    pub vrchat_oscquery: Option<String>,
    pub avatar_id: Option<String>,
    pub params_known: usize,
    pub packets: u64,
}

struct Running {
    cfg: OscInputConfig,
    stop: Arc<AtomicBool>,
    mdns: Option<ServiceDaemon>,
    registered: Vec<String>,
    udp_port: Option<u16>,
    http_port: Option<u16>,
}

pub struct OscInput {
    pub params: Arc<ParamStore>,
    /// Every parameter ever seen (persisted; for suggestions).
    pub catalog: Arc<ParamCatalog>,
    /// When `refresh_catalog` last looked VRChat up (rate limit).
    catalog_poke: Mutex<Option<Instant>>,
    vrchat_http: Arc<RwLock<Option<SocketAddr>>>,
    sink: Sink,
    /// Deliver `osc` events (some running script handles them).
    pub want_osc_events: Arc<AtomicBool>,
    packets: Arc<AtomicU64>,
    running: Mutex<Option<Running>>,
    http: reqwest::blocking::Client,
}

impl OscInput {
    pub fn new(sink: Sink, catalog: Arc<ParamCatalog>) -> Arc<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_millis(1500))
            .no_proxy()
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Arc::new(OscInput {
            params: Arc::new(ParamStore::new()),
            catalog,
            catalog_poke: Mutex::new(None),
            vrchat_http: Arc::new(RwLock::new(None)),
            sink,
            want_osc_events: Arc::new(AtomicBool::new(false)),
            packets: Arc::new(AtomicU64::new(0)),
            running: Mutex::new(None),
            http,
        })
    }

    pub fn status(&self) -> OscInputStatus {
        let r = self.running.lock().unwrap();
        OscInputStatus {
            running: r.is_some(),
            udp_port: r.as_ref().and_then(|r| r.udp_port),
            http_port: r.as_ref().and_then(|r| r.http_port),
            advertised: r.as_ref().is_some_and(|r| !r.registered.is_empty()),
            vrchat_oscquery: self.vrchat_http.read().unwrap().map(|a| a.to_string()),
            avatar_id: self.params.avatar_id(),
            params_known: self.params.len(),
            packets: self.packets.load(Ordering::Relaxed),
        }
    }

    /// Start (or restart with a changed config). Idempotent.
    pub fn ensure_started(self: &Arc<Self>, cfg: &OscInputConfig) {
        let mut g = self.running.lock().unwrap();
        if g.as_ref().is_some_and(|r| &r.cfg == cfg) {
            return;
        }
        if let Some(old) = g.take() {
            shutdown(old);
        }
        *g = Some(self.start(cfg.clone()));
    }

    pub fn stop(&self) {
        if let Some(r) = self.running.lock().unwrap().take() {
            shutdown(r);
            *self.vrchat_http.write().unwrap() = None;
            log::info!("OSC input stopped");
        }
    }

    fn start(self: &Arc<Self>, cfg: OscInputConfig) -> Running {
        let stop = Arc::new(AtomicBool::new(false));
        let mut running =
            Running { cfg: cfg.clone(), stop: stop.clone(), mdns: None, registered: Vec::new(), udp_port: None, http_port: None };

        // UDP receiver (only useful when something sends to it).
        if cfg.advertise || cfg.port != 0 {
            match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, cfg.port)) {
                Ok(sock) => {
                    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
                    running.udp_port = sock.local_addr().ok().map(|a| a.port());
                    let me = self.clone();
                    let st = stop.clone();
                    std::thread::Builder::new()
                        .name("osc-input".into())
                        .spawn(move || me.udp_loop(sock, st))
                        .ok();
                }
                Err(e) => log::warn!("OSC input: can't bind UDP port {}: {e}", cfg.port),
            }
        }

        let mdns = match ServiceDaemon::new() {
            Ok(d) => Some(d),
            Err(e) => {
                log::warn!("OSC input: mDNS unavailable ({e}); no OSCQuery");
                None
            }
        };

        // OSCQuery HTTP server + advertisement.
        if let (true, Some(udp_port), Some(mdns)) = (cfg.advertise, running.udp_port, mdns.as_ref()) {
            match TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)) {
                Ok(listener) => {
                    let http_port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
                    running.http_port = Some(http_port);
                    let st = stop.clone();
                    std::thread::Builder::new()
                        .name("oscquery-http".into())
                        .spawn(move || http_loop(listener, udp_port, st))
                        .ok();
                    let instance = format!("NemuriXR-{}", std::process::id());
                    let host = format!("nemurixr-{}.local.", std::process::id());
                    for (ty, port) in [(OSCJSON, http_port), (OSC_UDP, udp_port)] {
                        match ServiceInfo::new(ty, &instance, &host, (), port, None::<std::collections::HashMap<String, String>>) {
                            Ok(info) => {
                                let info = info.enable_addr_auto();
                                let full = info.get_fullname().to_string();
                                match mdns.register(info) {
                                    Ok(()) => running.registered.push(full),
                                    Err(e) => log::warn!("OSC input: mDNS register {ty}: {e}"),
                                }
                            }
                            Err(e) => log::warn!("OSC input: mDNS service {ty}: {e}"),
                        }
                    }
                    log::info!("OSC input: advertising OSCQuery as {instance} (OSC udp {udp_port}, http {http_port})");
                }
                Err(e) => log::warn!("OSC input: can't open the OSCQuery HTTP port: {e}"),
            }
        } else if let Some(p) = running.udp_port {
            log::info!("OSC input: listening on UDP {p} (not advertised)");
        }

        // Browse for VRChat's OSCQuery (types/values of the avatar's parameters).
        if let Some(d) = mdns.as_ref() {
            match d.browse(OSCJSON) {
                Ok(rx) => {
                    let me = self.clone();
                    let st = stop.clone();
                    std::thread::Builder::new()
                        .name("oscquery-browse".into())
                        .spawn(move || {
                            while !st.load(Ordering::SeqCst) {
                                match rx.recv_timeout(Duration::from_millis(500)) {
                                    Ok(ServiceEvent::ServiceResolved(info)) if is_vrchat(info.get_fullname()) => {
                                        let addr = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), info.get_port());
                                        let prev = me.vrchat_http.write().unwrap().replace(addr);
                                        if prev != Some(addr) {
                                            log::info!("OSC input: VRChat OSCQuery at {addr}");
                                            me.refresh_snapshot_later(Duration::ZERO);
                                        }
                                    }
                                    Ok(ServiceEvent::ServiceRemoved(_, full)) if is_vrchat(&full) => {
                                        *me.vrchat_http.write().unwrap() = None;
                                    }
                                    Ok(_) => {}
                                    Err(_) if rx.is_disconnected() => break, // daemon gone
                                    Err(_) => {}
                                }
                            }
                        })
                        .ok();
                }
                Err(e) => log::warn!("OSC input: mDNS browse: {e}"),
            }
        }
        running.mdns = mdns;
        running
    }

    fn udp_loop(self: Arc<Self>, sock: UdpSocket, stop: Arc<AtomicBool>) {
        let mut buf = vec![0u8; 65_536];
        let mut locals = LocalAddrs::default();
        while !stop.load(Ordering::SeqCst) {
            let (n, from) = match sock.recv_from(&mut buf) {
                Ok(x) => x,
                Err(_) => continue, // timeout: re-check stop
            };
            if !locals.contains(from.ip()) {
                continue; // not from this machine
            }
            self.packets.fetch_add(1, Ordering::Relaxed);
            if let Ok((_, packet)) = rosc::decoder::decode_udp(&buf[..n]) {
                self.handle_packet(packet, 0);
            }
        }
    }

    fn handle_packet(self: &Arc<Self>, p: OscPacket, depth: u8) {
        match p {
            OscPacket::Message(m) => self.handle_message(&m.addr, &m.args),
            OscPacket::Bundle(b) if depth < 4 => {
                for p in b.content {
                    self.handle_packet(p, depth + 1);
                }
            }
            OscPacket::Bundle(_) => {}
        }
    }

    fn handle_message(self: &Arc<Self>, addr: &str, args: &[OscType]) {
        if addr == "/avatar/change" {
            if let Some(OscType::String(id)) = args.first() {
                self.catalog.avatar_changed(id);
                if self.params.avatar_changed(id) {
                    (self.sink)(Event::AvatarChanged { avatar_id: id.clone() });
                }
                self.refresh_snapshot_later(Duration::from_secs(1));
            }
            return;
        }
        let Some(name) = addr.strip_prefix(oscquery::PARAMS_PREFIX) else { return };
        let value = match args.first() {
            Some(OscType::Bool(b)) => OscValue::Bool(*b),
            Some(OscType::Int(i)) => OscValue::Int(*i),
            Some(OscType::Float(f)) => OscValue::Float(*f),
            _ => return,
        };
        if name.is_empty() || name.len() > 128 {
            return;
        }
        self.params.observe(name, value);
        let ty = self.params.get(name).map_or(value.param_type(), |(t, _)| t);
        self.catalog.seen(name, ty, nemurixr_scripting::wall_ms());
        if self.want_osc_events.load(Ordering::Relaxed) {
            let value = self.params.get(name).map_or(value, |(_, v)| v);
            (self.sink)(Event::Osc { name: name.to_string(), value });
        }
    }

    /// Fetch VRChat's `/avatar` tree after `delay` (off-thread).
    fn refresh_snapshot_later(self: &Arc<Self>, delay: Duration) {
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let Some(addr) = *me.vrchat_http.read().unwrap() else { return };
            let Some(v) = me.get_json(addr, "/avatar") else { return };
            let id = oscquery::avatar_id(&v);
            let params = oscquery::collect_params(&v);
            log::info!("OSC input: avatar {} has {} parameters", id.as_deref().unwrap_or("?"), params.len());
            me.catalog.listed(id.as_deref(), params.iter().map(|(n, t, _)| (n.clone(), *t)), nemurixr_scripting::wall_ms());
            me.params.apply_snapshot(id, params, true);
        });
    }

    /// Bring the catalog up to date with the avatar VRChat has on now, at most
    /// every 15 s (in the background). Returns true if a lookup started. While
    /// the input runs, that's a fresh `/avatar` fetch; otherwise VRChat's
    /// OSCQuery service is looked up once over mDNS (≤ 2 s) and fetched.
    pub fn refresh_catalog(self: &Arc<Self>) -> bool {
        {
            let mut last = self.catalog_poke.lock().unwrap();
            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
                return false;
            }
            *last = Some(Instant::now());
        }
        if self.running.lock().unwrap().is_some() && self.vrchat_http.read().unwrap().is_some() {
            self.refresh_snapshot_later(Duration::ZERO);
            return true;
        }
        let me = self.clone();
        std::thread::Builder::new()
            .name("param-catalog".into())
            .spawn(move || {
                let Some(addr) = find_vrchat_oscquery(Duration::from_secs(2)) else { return };
                let Some(v) = me.get_json(addr, "/avatar") else { return };
                let id = oscquery::avatar_id(&v);
                let params = oscquery::collect_params(&v);
                me.catalog.listed(id.as_deref(), params.into_iter().map(|(n, t, _)| (n, t)), nemurixr_scripting::wall_ms());
            })
            .is_ok()
    }

    fn get_json(&self, addr: SocketAddr, path: &str) -> Option<serde_json::Value> {
        let resp = self.http.get(format!("http://{addr}{path}")).send().ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().ok()
    }

    /// A parameter's type + current value: live from VRChat's OSCQuery when
    /// reachable (a 404 means the avatar doesn't have it), else what we know.
    pub fn lookup(&self, name: &str) -> Option<(ParamType, OscValue)> {
        let addr = *self.vrchat_http.read().unwrap();
        if let Some(addr) = addr {
            let url = format!("http://{addr}{}", oscquery::param_path(name));
            match self.http.get(url).timeout(Duration::from_millis(500)).send() {
                Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                    self.params.set_one(name, None);
                    return None;
                }
                Ok(r) if r.status().is_success() => {
                    if let Some(found) = r.json::<serde_json::Value>().ok().as_ref().and_then(oscquery::node_value) {
                        self.params.set_one(name, Some(found));
                        return self.params.get(name);
                    }
                }
                _ => {} // unreachable / odd reply: fall back to what we know
            }
        }
        self.params.get(name)
    }
}

fn is_vrchat(fullname: &str) -> bool {
    fullname.to_lowercase().contains("vrchat")
}

/// VRChat's OSCQuery HTTP endpoint, looked up once over mDNS.
fn find_vrchat_oscquery(timeout: Duration) -> Option<SocketAddr> {
    let d = ServiceDaemon::new().ok()?;
    let found = (|| {
        let rx = d.browse(OSCJSON).ok()?;
        let end = Instant::now() + timeout;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match rx.recv_timeout(left) {
                Ok(ServiceEvent::ServiceResolved(info)) if is_vrchat(info.get_fullname()) => {
                    return Some(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), info.get_port()));
                }
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    })();
    let _ = d.shutdown();
    found
}

fn shutdown(r: Running) {
    r.stop.store(true, Ordering::SeqCst);
    if let Some(d) = r.mdns {
        for full in &r.registered {
            if let Ok(rx) = d.unregister(full) {
                let _ = rx.recv_timeout(Duration::from_secs(1));
            }
        }
        let _ = d.shutdown();
    }
}

/// This machine's own IPv4 addresses (loopback + interfaces), refreshed now
/// and then, for the "only local senders" check.
#[derive(Default)]
struct LocalAddrs {
    set: HashSet<IpAddr>,
    at: Option<Instant>,
}

impl LocalAddrs {
    fn contains(&mut self, ip: IpAddr) -> bool {
        if ip.is_loopback() {
            return true;
        }
        if self.at.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) || !self.set.contains(&ip) {
            // Refresh at most once a second for unknown sources.
            if self.at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                self.set = if_addrs::get_if_addrs().map(|v| v.into_iter().map(|i| i.ip()).collect()).unwrap_or_default();
                self.at = Some(Instant::now());
            }
        }
        self.set.contains(&ip)
    }
}

fn http_loop(listener: TcpListener, udp_port: u16, stop: Arc<AtomicBool>) {
    let _ = listener.set_nonblocking(true);
    let mut locals = LocalAddrs::default();
    let name = format!("NemuriXR-{}", std::process::id());
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                if !locals.contains(peer.ip()) {
                    continue; // dropped: closes the connection
                }
                serve(stream, &name, udp_port);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Answer one OSCQuery request (GET only, small, then close).
fn serve(mut stream: TcpStream, name: &str, udp_port: u16) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut buf = [0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        match stream.read(&mut buf[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                len += n;
                if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
        }
    }
    let head = String::from_utf8_lossy(&buf[..len]);
    let line = head.lines().next().unwrap_or("");
    let (code, body) = match oscquery::parse_request_line(line) {
        Some(target) => oscquery::route(target, name, udp_port),
        None => (400, "{}".to_string()),
    };
    let reason = match code {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    };
    let resp = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> (Arc<OscInput>, Arc<Mutex<Vec<Event>>>) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        (OscInput::new(Arc::new(move |e| g.lock().unwrap().push(e)), Arc::new(ParamCatalog::in_memory())), got)
    }

    #[test]
    fn handles_avatar_change_and_parameters() {
        let (inp, got) = input();
        inp.handle_message("/avatar/change", &[OscType::String("avtr_1".into())]);
        inp.handle_message("/avatar/parameters/Flag", &[OscType::Bool(true)]);
        assert_eq!(inp.params.get("Flag"), Some((ParamType::Bool, OscValue::Bool(true))));
        assert_eq!(*got.lock().unwrap(), vec![Event::AvatarChanged { avatar_id: "avtr_1".into() }], "no osc events unless wanted");
        inp.want_osc_events.store(true, Ordering::SeqCst);
        inp.handle_message("/avatar/parameters/Go/Stationary", &[OscType::Int(1)]);
        inp.handle_message("/chatbox/input", &[OscType::String("x".into())]);
        inp.handle_message("/avatar/change", &[OscType::String("avtr_1".into())]); // same avatar
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1], Event::Osc { name: "Go/Stationary".into(), value: OscValue::Int(1) });
    }

    #[test]
    fn lookup_without_vrchat_uses_known_values() {
        let (inp, _) = input();
        assert_eq!(inp.lookup("X"), None);
        inp.params.observe("X", OscValue::Float(0.5));
        assert_eq!(inp.lookup("X"), Some((ParamType::Float, OscValue::Float(0.5))));
    }

    #[test]
    fn loopback_is_local_and_others_are_not() {
        let mut l = LocalAddrs::default();
        assert!(l.contains(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!l.contains("203.0.113.7".parse().unwrap()));
    }

    #[test]
    fn serves_oscquery_over_http_and_receives_udp() {
        // A real round trip on loopback: HOST_INFO over HTTP, then OSC over UDP.
        let (inp, got) = input();
        inp.want_osc_events.store(true, Ordering::SeqCst);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let http_port = listener.local_addr().unwrap().port();
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let udp_port = sock.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        std::thread::spawn(move || http_loop(listener, udp_port, st));
        let (i2, st) = (inp.clone(), stop.clone());
        std::thread::spawn(move || i2.udp_loop(sock, st));

        let http = reqwest::blocking::Client::builder().no_proxy().build().unwrap();
        let get = |path: &str| -> serde_json::Value {
            http.get(format!("http://127.0.0.1:{http_port}{path}")).send().unwrap().json().unwrap()
        };
        let info = get("/?HOST_INFO");
        assert_eq!(info["OSC_PORT"], udp_port);
        let root = get("/");
        assert!(root["CONTENTS"]["avatar"]["CONTENTS"]["change"].is_object());

        let msg = OscPacket::Message(rosc::OscMessage { addr: "/avatar/parameters/Enabled".into(), args: vec![OscType::Bool(false)] });
        let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        tx.send_to(&rosc::encoder::encode(&msg).unwrap(), ("127.0.0.1", udp_port)).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        while got.lock().unwrap().is_empty() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::SeqCst);
        assert_eq!(
            *got.lock().unwrap(),
            vec![Event::Osc { name: "Enabled".into(), value: OscValue::Bool(false) }]
        );
    }
}
