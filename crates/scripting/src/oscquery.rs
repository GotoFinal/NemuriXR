// OSCQuery pieces (no I/O, so they can be tested):
//  - reading VRChat's tree (`/avatar`, `/avatar/parameters/...`) into typed
//    parameters + the current avatar id;
//  - what NemuriXR's own OSCQuery service answers: HOST_INFO (where to send
//    OSC) and a namespace with `/avatar/change` and `/avatar/parameters`, which
//    is what makes VRChat send avatar data to a service.
use serde_json::{json, Value};

use crate::value::{OscValue, ParamType};

pub const PARAMS_PREFIX: &str = "/avatar/parameters/";

/// A node's first VALUE + TYPE as a parameter value (bool/int/float only).
pub fn node_value(node: &Value) -> Option<(ParamType, OscValue)> {
    let ty = node.get("TYPE").and_then(Value::as_str)?;
    let v0 = node.get("VALUE").and_then(Value::as_array).and_then(|a| a.first());
    match ty {
        "T" | "F" => {
            let b = v0.and_then(Value::as_bool).unwrap_or(ty == "T");
            Some((ParamType::Bool, OscValue::Bool(b)))
        }
        "i" => {
            let i = v0.and_then(Value::as_i64).or_else(|| v0.and_then(Value::as_f64).map(|f| f as i64)).unwrap_or(0);
            Some((ParamType::Int, OscValue::Int(i.clamp(i32::MIN as i64, i32::MAX as i64) as i32)))
        }
        "f" | "d" => {
            let f = v0.and_then(Value::as_f64).unwrap_or(0.0);
            Some((ParamType::Float, OscValue::Float(f as f32)))
        }
        _ => None,
    }
}

/// Every typed parameter under a node (recursing into containers such as
/// `Go/…`), named by its path after `/avatar/parameters/`.
pub fn collect_params(node: &Value) -> Vec<(String, ParamType, OscValue)> {
    let mut out = Vec::new();
    walk(node, 0, &mut out);
    out
}

fn walk(node: &Value, depth: usize, out: &mut Vec<(String, ParamType, OscValue)>) {
    if depth > 16 || out.len() >= 4096 {
        return;
    }
    if let (Some(path), Some((ty, v))) = (node.get("FULL_PATH").and_then(Value::as_str), node_value(node)) {
        if let Some(name) = path.strip_prefix(PARAMS_PREFIX) {
            if !name.is_empty() {
                out.push((name.to_string(), ty, v));
            }
        }
    }
    if let Some(contents) = node.get("CONTENTS").and_then(Value::as_object) {
        for child in contents.values() {
            walk(child, depth + 1, out);
        }
    }
}

/// The avatar id from VRChat's `/avatar` node (`CONTENTS.change.VALUE[0]`)
/// or a `/avatar/change` node itself.
pub fn avatar_id(node: &Value) -> Option<String> {
    let change = match node.get("FULL_PATH").and_then(Value::as_str) {
        Some("/avatar/change") => node,
        _ => node.get("CONTENTS")?.get("change")?,
    };
    change
        .get("VALUE")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The URL path for one of VRChat's parameters (each segment escaped).
pub fn param_path(name: &str) -> String {
    let mut p = String::from("/avatar/parameters");
    for seg in name.split('/') {
        p.push('/');
        for b in seg.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                p.push(b as char);
            } else {
                p.push_str(&format!("%{b:02X}"));
            }
        }
    }
    p
}

// ---- our service --------------------------------------------------------------

pub fn host_info(name: &str, osc_port: u16) -> Value {
    json!({
        "NAME": name,
        "EXTENSIONS": { "ACCESS": true, "CLIPMODE": false, "RANGE": false, "TYPE": true, "VALUE": false },
        "OSC_IP": "127.0.0.1",
        "OSC_PORT": osc_port,
        "OSC_TRANSPORT": "UDP",
    })
}

fn change_node() -> Value {
    json!({ "FULL_PATH": "/avatar/change", "ACCESS": 2, "TYPE": "s", "DESCRIPTION": "avatar id (received)" })
}

fn parameters_node() -> Value {
    json!({ "FULL_PATH": "/avatar/parameters", "ACCESS": 0, "CONTENTS": {}, "DESCRIPTION": "avatar parameters (received)" })
}

fn avatar_node() -> Value {
    json!({
        "FULL_PATH": "/avatar",
        "ACCESS": 0,
        "CONTENTS": { "change": change_node(), "parameters": parameters_node() },
    })
}

fn root_node() -> Value {
    json!({ "FULL_PATH": "/", "ACCESS": 0, "DESCRIPTION": "NemuriXR", "CONTENTS": { "avatar": avatar_node() } })
}

/// Answer one HTTP GET target (`/path?QUERY`) of our OSCQuery service:
/// (status, JSON body).
pub fn route(target: &str, name: &str, osc_port: u16) -> (u16, String) {
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    if query.is_some_and(|q| q.split('&').any(|kv| kv == "HOST_INFO")) {
        return (200, host_info(name, osc_port).to_string());
    }
    let path = if path.len() > 1 { path.trim_end_matches('/') } else { path };
    let node = match path {
        "" | "/" => root_node(),
        "/avatar" => avatar_node(),
        "/avatar/change" => change_node(),
        "/avatar/parameters" => parameters_node(),
        _ => return (404, json!({ "error": "not found" }).to_string()),
    };
    (200, node.to_string())
}

/// `GET /x HTTP/1.1` → the target, for GET only.
pub fn parse_request_line(line: &str) -> Option<&str> {
    let mut it = line.split_whitespace();
    let method = it.next()?;
    let target = it.next()?;
    let version = it.next()?;
    (method == "GET" && version.starts_with("HTTP/1.") && target.starts_with('/') && target.len() <= 512).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shape of VRChat's OSCQuery reply (trimmed).
    const VRC_AVATAR: &str = r#"{
      "FULL_PATH": "/avatar", "ACCESS": 0, "CONTENTS": {
        "change": { "FULL_PATH": "/avatar/change", "ACCESS": 3, "TYPE": "s", "VALUE": ["avtr_1234"] },
        "parameters": { "FULL_PATH": "/avatar/parameters", "ACCESS": 0, "CONTENTS": {
          "Flag": { "FULL_PATH": "/avatar/parameters/Flag", "ACCESS": 3, "TYPE": "T", "VALUE": [false] },
          "Stage": { "FULL_PATH": "/avatar/parameters/Stage", "ACCESS": 3, "TYPE": "i", "VALUE": [2] },
          "VelocityX": { "FULL_PATH": "/avatar/parameters/VelocityX", "ACCESS": 1, "TYPE": "f", "VALUE": [0.25] },
          "Go": { "FULL_PATH": "/avatar/parameters/Go", "ACCESS": 0, "CONTENTS": {
            "Stationary": { "FULL_PATH": "/avatar/parameters/Go/Stationary", "ACCESS": 3, "TYPE": "T", "VALUE": [true] }
          } }
        } }
      } }"#;

    #[test]
    fn reads_vrchat_parameters_and_avatar() {
        let v: Value = serde_json::from_str(VRC_AVATAR).unwrap();
        assert_eq!(avatar_id(&v).as_deref(), Some("avtr_1234"));
        let mut ps = collect_params(&v);
        ps.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            ps,
            vec![
                ("Flag".into(), ParamType::Bool, OscValue::Bool(false)),
                ("Go/Stationary".into(), ParamType::Bool, OscValue::Bool(true)),
                ("Stage".into(), ParamType::Int, OscValue::Int(2)),
                ("VelocityX".into(), ParamType::Float, OscValue::Float(0.25)),
            ]
        );
        // A bool may be reported by its type tag alone.
        let n: Value = serde_json::from_str(r#"{"FULL_PATH":"/avatar/parameters/X","TYPE":"T"}"#).unwrap();
        assert_eq!(node_value(&n), Some((ParamType::Bool, OscValue::Bool(true))));
    }

    #[test]
    fn escapes_parameter_paths() {
        assert_eq!(param_path("Go/Stationary"), "/avatar/parameters/Go/Stationary");
        assert_eq!(param_path("a b?"), "/avatar/parameters/a%20b%3F");
    }

    #[test]
    fn serves_host_info_and_an_avatar_namespace() {
        let (code, body) = route("/?HOST_INFO", "NemuriXR", 40123);
        assert_eq!(code, 200);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["OSC_PORT"], 40123);
        assert_eq!(v["OSC_IP"], "127.0.0.1");
        assert_eq!(v["OSC_TRANSPORT"], "UDP");
        let (_, body) = route("/", "NemuriXR", 1);
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["CONTENTS"]["avatar"]["CONTENTS"]["change"]["FULL_PATH"], "/avatar/change");
        assert_eq!(route("/avatar/", "n", 1).0, 200);
        assert_eq!(route("/etc/passwd", "n", 1).0, 404);
        assert_eq!(parse_request_line("GET /?HOST_INFO HTTP/1.1"), Some("/?HOST_INFO"));
        assert_eq!(parse_request_line("POST / HTTP/1.1"), None);
        assert_eq!(parse_request_line("GET http://x/ HTTP/1.1"), None);
    }
}
