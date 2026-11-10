// Per-script settings.
//
// A script declares its settings once, at its top level, with
// `local cfg = settings { … }`: a list of typed entries (key, type, label,
// help, group, default and per-type limits). The user edits the values in the
// Scripts tab; NemuriXR keeps them in its config under
// `scripting.settings[<file name>][<key>]`. The script gets a read-only table
// of the effective values: the stored value if it's valid for the declared
// type, else the default (with a warning in the script's log and the UI).
//
// Stored keys the script doesn't declare (any more) are kept in the config, so
// a setting that's removed for a while isn't lost, but they're never passed to
// the script. Changing a value in the Scripts tab reloads the script.
//
// Live settings: an entry with `on_change = function(new, old) … end` (or
// `live = true`) doesn't reload the script when it changes. The running
// script's table gets the new value in place and `on_change` is called. The
// Scripts tab saves such fields as you type.
//
// Buttons: `{ key = "test", type = "button", on_click = function() … end }`
// shows a button in the Scripts tab that calls `on_click` in the running
// script. A button has no value and nothing is stored for it.
//
// The schema is only known once the script's top level has run `settings`.
// For a script that's switched off, the manager runs the top level once as a
// dry run (no host access at all) to read it; see `ScriptManager::settings`.
use std::collections::BTreeMap;
use std::sync::Arc;

use mlua::{Function, Lua, Table, Value};
use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::param_script;

/// Most settings one script may declare.
pub const MAX_SETTINGS: usize = 64;
/// Longest setting key.
pub const MAX_KEY_LEN: usize = 64;
/// Longest label.
pub const MAX_LABEL_LEN: usize = 128;
/// Longest help text.
pub const MAX_HELP_LEN: usize = 1024;
/// Longest group heading.
pub const MAX_GROUP_LEN: usize = 64;
/// Most options of a `choice`.
pub const MAX_OPTIONS: usize = 64;
/// Longest `choice` option.
pub const MAX_OPTION_LEN: usize = 128;
/// `max_length` of a `string` setting that doesn't give one.
pub const DEFAULT_STRING_LEN: usize = 256;
/// Largest `max_length` a `string` setting may ask for.
pub const MAX_STRING_LEN: usize = 4096;
/// Most items of a `list` / lines of a `lines` setting (= `param_script`'s cap).
pub const MAX_ITEMS: usize = param_script::MAX_LINES;
/// Longest `list` item / `lines` line.
pub const MAX_ITEM_LEN: usize = 256;
/// Most bytes one script's stored settings may take (as JSON).
pub const MAX_TOTAL_BYTES: usize = 64 * 1024;

/// A setting's type and its type-specific limits.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    Bool,
    Number {
        min: Option<f64>,
        max: Option<f64>,
        /// The Scripts tab's increment (a hint; values aren't snapped to it).
        step: Option<f64>,
        /// Whole numbers only.
        integer: bool,
    },
    String {
        /// In characters.
        max_length: usize,
    },
    Choice {
        options: Vec<String>,
    },
    /// An avatar parameter name (`""` = none). The Scripts tab suggests the
    /// parameters it has seen.
    Param,
    /// A list of strings (one per line in the Scripts tab).
    List,
    /// A `param_script` list (one line per entry), checked line by line.
    Lines,
    /// A button in the Scripts tab that calls the script's `on_click`. No value.
    Button,
}

impl Kind {
    pub fn is_button(&self) -> bool {
        matches!(self, Kind::Button)
    }
}

/// One declared setting.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    pub key: String,
    /// Shown in the Scripts tab (the key if the script gave none).
    pub label: String,
    pub help: Option<String>,
    /// A heading the Scripts tab shows above the first setting of each run of
    /// settings with the same group.
    pub group: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
    /// Already validated against `kind` (`null` for a button).
    pub default: Json,
    /// Changes reach the running script in place (`on_change` / `live = true`)
    /// instead of reloading it. Always true for a button.
    pub live: bool,
}

/// A script's settings, in the order they're shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Schema {
    pub settings: Vec<Setting>,
}

impl Schema {
    pub fn get(&self, key: &str) -> Option<&Setting> {
        self.settings.iter().find(|s| s.key == key)
    }

    /// Is `key` a button?
    pub fn is_button(&self, key: &str) -> bool {
        self.get(key).is_some_and(|s| s.kind.is_button())
    }
}

/// The functions a `settings { … }` declaration carries: `on_change` of live
/// settings and `on_click` of buttons, by key.
pub type Callbacks = Vec<(String, Function)>;

/// What a script's top level said about its settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Declared {
    /// `None`: the script doesn't declare settings, or failed before it did.
    pub schema: Option<Arc<Schema>>,
    /// Why the top level failed, if it did (compile or runtime error).
    pub error: Option<String>,
}

// ---- declaring (from Lua) -------------------------------------------------------

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Integer(_) => "number",
        other => other.type_name(),
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Integer(i) => Some(*i as f64),
        Value::Number(n) => Some(*n),
        _ => None,
    }
}

fn valid_key(k: &str) -> bool {
    let mut b = k.bytes();
    k.len() <= MAX_KEY_LEN
        && b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// A string field of a setting declaration, length-checked.
fn text_field(v: Value, what: &str, max: usize) -> Result<String, String> {
    match v {
        Value::String(s) => {
            let s = s.to_string_lossy();
            if s.chars().count() > max {
                return Err(format!("{what} is longer than {max} characters"));
            }
            Ok(s)
        }
        other => Err(format!("{what} must be a string, got {}", type_name(&other))),
    }
}

fn number_field(v: Value, what: &str) -> Result<f64, String> {
    match number(&v) {
        Some(n) if n.is_finite() => Ok(n),
        Some(_) => Err(format!("{what} must be a finite number")),
        None => Err(format!("{what} must be a number, got {}", type_name(&v))),
    }
}

/// A Lua array of strings (nothing but `1..n` keys).
fn string_array(t: &Table, what: &str) -> Result<Vec<String>, String> {
    let n = t.raw_len();
    let mut out = Vec::with_capacity(n.min(MAX_ITEMS));
    let mut count = 0usize;
    for pair in t.clone().pairs::<Value, Value>() {
        pair.map_err(|e| e.to_string())?;
        count += 1;
    }
    if count != n {
        return Err(format!("{what} must be a list of strings (no other keys)"));
    }
    if n > MAX_ITEMS {
        return Err(format!("{what} has more than {MAX_ITEMS} entries"));
    }
    for v in t.clone().sequence_values::<Value>() {
        match v.map_err(|e| e.to_string())? {
            Value::String(s) => out.push(s.to_string_lossy()),
            other => return Err(format!("{what} must contain strings only, got {}", type_name(&other))),
        }
    }
    Ok(out)
}

/// A Lua value as the JSON a setting stores (lists become arrays).
fn lua_to_json(v: Value, what: &str) -> Result<Json, String> {
    Ok(match v {
        Value::Boolean(b) => Json::Bool(b),
        Value::Integer(_) | Value::Number(_) => {
            let n = number(&v).unwrap_or(f64::NAN);
            serde_json::Number::from_f64(n).map(Json::Number).ok_or_else(|| format!("{what} must be a finite number"))?
        }
        Value::String(s) => Json::String(s.to_string_lossy()),
        Value::Table(t) => Json::Array(string_array(&t, what)?.into_iter().map(Json::String).collect()),
        other => return Err(format!("{what}: unsupported value of type {}", type_name(&other))),
    })
}

const COMMON_FIELDS: [&str; 4] = ["key", "type", "label", "help"];
/// Every type but `button`.
const VALUE_FIELDS: [&str; 4] = ["group", "default", "on_change", "live"];

fn allowed_fields(ty: &str) -> &'static [&'static str] {
    match ty {
        "number" => &["min", "max", "step", "integer"],
        "string" => &["max_length"],
        "choice" => &["options"],
        "button" => &["group", "on_click"],
        _ => &[],
    }
}

const TYPES: &str = "bool, number, string, choice, param, list, lines or button";

/// One `{ key = …, type = …, … }` entry. `key` is the map key in the map form.
/// Returns the setting and its `on_change` / `on_click` function, if any.
fn parse_entry(t: &Table, map_key: Option<&str>) -> Result<(Setting, Option<Function>), String> {
    let mut fields: BTreeMap<String, Value> = BTreeMap::new();
    for pair in t.clone().pairs::<Value, Value>() {
        let (k, v) = pair.map_err(|e| e.to_string())?;
        match k {
            Value::String(s) => {
                fields.insert(s.to_string_lossy(), v);
            }
            other => return Err(format!("field names must be strings, got {}", type_name(&other))),
        }
    }
    let key = match (fields.remove("key"), map_key) {
        (Some(v), None) => text_field(v, "key", MAX_KEY_LEN + 1)?,
        (None, Some(k)) => k.to_string(),
        (Some(v), Some(k)) => {
            let own = text_field(v, "key", MAX_KEY_LEN + 1)?;
            if own != k {
                return Err(format!("key {own:?} doesn't match its table key {k:?}"));
            }
            own
        }
        (None, None) => return Err("missing `key`".into()),
    };
    if !valid_key(&key) {
        return Err(format!(
            "invalid key {key:?} (letters, digits and _, not starting with a digit, at most {MAX_KEY_LEN} characters)"
        ));
    }
    let at = |e: String| format!("setting {key:?}: {e}");
    let ty = match fields.remove("type") {
        Some(v) => text_field(v, "type", 16).map_err(at)?,
        None => return Err(at(format!("missing `type` ({TYPES})"))),
    };
    let is_button = ty == "button";
    for f in fields.keys() {
        let common = COMMON_FIELDS.contains(&f.as_str()) || (!is_button && VALUE_FIELDS.contains(&f.as_str()));
        if !common && !allowed_fields(&ty).contains(&f.as_str()) {
            return Err(at(format!("unknown field {f:?} for a {ty} setting")));
        }
    }
    let function = |v: Option<Value>, what: &str| -> Result<Option<Function>, String> {
        match v {
            None | Some(Value::Nil) => Ok(None),
            Some(Value::Function(f)) => Ok(Some(f)),
            Some(other) => Err(format!("{what} must be a function, got {}", type_name(&other))),
        }
    };
    let callback = if is_button {
        let f = function(fields.remove("on_click"), "on_click").map_err(at)?;
        Some(f.ok_or_else(|| at("a button needs `on_click = function() … end`".into()))?)
    } else {
        function(fields.remove("on_change"), "on_change").map_err(at)?
    };
    let live = is_button
        || callback.is_some()
        || match fields.remove("live") {
            None | Some(Value::Nil) => false,
            Some(Value::Boolean(b)) => b,
            Some(other) => return Err(at(format!("live must be true or false, got {}", type_name(&other)))),
        };
    let label = match fields.remove("label") {
        Some(v) => text_field(v, "label", MAX_LABEL_LEN).map_err(at)?,
        None => key.clone(),
    };
    let help = fields.remove("help").map(|v| text_field(v, "help", MAX_HELP_LEN)).transpose().map_err(at)?;
    let group = fields.remove("group").map(|v| text_field(v, "group", MAX_GROUP_LEN)).transpose().map_err(at)?;
    let kind = match ty.as_str() {
        "bool" => Kind::Bool,
        "number" => {
            let min = fields.remove("min").map(|v| number_field(v, "min")).transpose().map_err(at)?;
            let max = fields.remove("max").map(|v| number_field(v, "max")).transpose().map_err(at)?;
            let step = fields.remove("step").map(|v| number_field(v, "step")).transpose().map_err(at)?;
            let integer = match fields.remove("integer") {
                None | Some(Value::Nil) => false,
                Some(Value::Boolean(b)) => b,
                Some(other) => return Err(at(format!("integer must be true or false, got {}", type_name(&other)))),
            };
            if let (Some(a), Some(b)) = (min, max) {
                if a > b {
                    return Err(at(format!("min ({a}) is greater than max ({b})")));
                }
            }
            if step.is_some_and(|s| s <= 0.0) {
                return Err(at("step must be greater than 0".into()));
            }
            if integer && [min, max, step].iter().flatten().any(|n| n.fract() != 0.0) {
                return Err(at("min, max and step of an integer setting must be whole numbers".into()));
            }
            Kind::Number { min, max, step, integer }
        }
        "string" => {
            let max_length = match fields.remove("max_length") {
                None => DEFAULT_STRING_LEN,
                Some(v) => {
                    let n = number_field(v, "max_length").map_err(at)?;
                    if n.fract() != 0.0 || n < 1.0 || n > MAX_STRING_LEN as f64 {
                        return Err(at(format!("max_length must be a whole number from 1 to {MAX_STRING_LEN}")));
                    }
                    n as usize
                }
            };
            Kind::String { max_length }
        }
        "choice" => {
            let options = match fields.remove("options") {
                Some(Value::Table(t)) => string_array(&t, "options").map_err(at)?,
                Some(other) => return Err(at(format!("options must be a list of strings, got {}", type_name(&other)))),
                None => return Err(at("missing `options`".into())),
            };
            if options.is_empty() || options.len() > MAX_OPTIONS {
                return Err(at(format!("a choice needs 1 to {MAX_OPTIONS} options")));
            }
            for (i, o) in options.iter().enumerate() {
                if o.is_empty() || o.chars().count() > MAX_OPTION_LEN {
                    return Err(at(format!("options must be 1 to {MAX_OPTION_LEN} characters")));
                }
                if options[..i].contains(o) {
                    return Err(at(format!("option {o:?} is listed twice")));
                }
            }
            Kind::Choice { options }
        }
        "param" => Kind::Param,
        "list" => Kind::List,
        "lines" => Kind::Lines,
        "button" => Kind::Button,
        other => return Err(at(format!("unknown type {other:?} ({TYPES})"))),
    };
    let default = match fields.remove("default") {
        None | Some(Value::Nil) => implicit_default(&kind),
        Some(v) => {
            let j = lua_to_json(v, "default").map_err(at)?;
            validate(&kind, &j).map_err(|e| at(format!("default: {e}")))?
        }
    };
    Ok((Setting { key, label, help, group, kind, default, live }, callback))
}

/// The default of a setting that doesn't give one.
fn implicit_default(kind: &Kind) -> Json {
    match kind {
        Kind::Bool => Json::Bool(false),
        Kind::Number { min, max, integer, .. } => {
            let n = match (min, max) {
                (Some(a), _) if *a > 0.0 => *a,
                (_, Some(b)) if *b < 0.0 => *b,
                _ => 0.0,
            };
            number_json(n, *integer)
        }
        Kind::String { .. } | Kind::Param => Json::String(String::new()),
        Kind::Choice { options } => Json::String(options[0].clone()),
        Kind::List | Kind::Lines => Json::Array(Vec::new()),
        Kind::Button => Json::Null,
    }
}

/// Parse the table given to `settings { … }`.
///
/// Two forms: a **list** of entries, each with its `key`
/// (`{ { key = "a", type = "bool" }, … }`) — shown in that order — or a
/// **map** keyed by setting key (`{ a = { type = "bool" }, … }`) — Lua tables
/// don't keep their order, so these are shown sorted by key.
pub fn parse_schema(t: &Table) -> Result<(Schema, Callbacks), String> {
    let n = t.raw_len();
    let mut entries: Vec<(Option<String>, Table)> = Vec::new();
    let mut count = 0usize;
    for pair in t.clone().pairs::<Value, Value>() {
        let (k, v) = pair.map_err(|e| e.to_string())?;
        count += 1;
        if count > MAX_SETTINGS {
            return Err(format!("too many settings (max {MAX_SETTINGS})"));
        }
        let Value::Table(entry) = v else {
            return Err(format!("each setting must be a table, got {}", type_name(&v)));
        };
        match k {
            Value::Integer(_) | Value::Number(_) if n > 0 => entries.push((None, entry)),
            Value::String(s) if n == 0 => entries.push((Some(s.to_string_lossy()), entry)),
            _ => return Err("use either a list of settings ({ { key = … }, … }) or a table keyed by setting key, not both".into()),
        }
    }
    if n > 0 && count != n {
        return Err("use either a list of settings ({ { key = … }, … }) or a table keyed by setting key, not both".into());
    }
    let mut parsed = Vec::with_capacity(entries.len());
    if n > 0 {
        // Pairs aren't in order; the sequence is.
        for v in t.clone().sequence_values::<Table>() {
            parsed.push(parse_entry(&v.map_err(|e| e.to_string())?, None)?);
        }
    } else {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, entry) in &entries {
            parsed.push(parse_entry(entry, k.as_deref())?);
        }
    }
    let mut settings = Vec::with_capacity(parsed.len());
    let mut callbacks = Vec::new();
    for (s, f) in parsed {
        if settings.iter().any(|o: &Setting| o.key == s.key) {
            return Err(format!("setting {:?} is declared twice", s.key));
        }
        if let Some(f) = f {
            callbacks.push((s.key.clone(), f));
        }
        settings.push(s);
    }
    Ok((Schema { settings }, callbacks))
}

// ---- validating values ----------------------------------------------------------

/// A number for the config: whole numbers as integers (`5000`, not `5000.0`).
fn number_json(n: f64, integer: bool) -> Json {
    if integer || (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_992.0) {
        Json::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map(Json::Number).unwrap_or(Json::Null)
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// Check a value against a setting type. Returns it normalised (whole numbers
/// of an integer setting as integers).
pub fn validate(kind: &Kind, v: &Json) -> Result<Json, String> {
    match kind {
        Kind::Button => Err("a button has no value".into()),
        Kind::Bool => v.as_bool().map(Json::Bool).ok_or_else(|| "expected true or false".to_string()),
        Kind::Number { min, max, integer, .. } => {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or("expected a number")?;
            if *integer && (n.fract() != 0.0 || n.abs() > 9_007_199_254_740_992.0) {
                return Err("expected a whole number".into());
            }
            if let Some(a) = min.filter(|a| n < *a) {
                return Err(format!("must be at least {a}"));
            }
            if let Some(b) = max.filter(|b| n > *b) {
                return Err(format!("must be at most {b}"));
            }
            Ok(number_json(n, *integer))
        }
        Kind::String { max_length } => {
            let s = v.as_str().ok_or("expected text")?;
            if s.chars().count() > *max_length {
                return Err(format!("longer than {max_length} characters"));
            }
            if has_control(s) {
                return Err("must be a single line without control characters".into());
            }
            Ok(Json::String(s.to_string()))
        }
        Kind::Param => {
            let s = v.as_str().ok_or("expected a parameter name")?;
            if !s.is_empty() {
                if s.len() > 128 {
                    return Err("parameter names are at most 128 characters".into());
                }
                if s.starts_with('/') {
                    return Err("just the parameter name, without /avatar/parameters/".into());
                }
                if let Some(c) = s.chars().find(|c| c.is_control() || c.is_whitespace() || "#*,?[]{}".contains(*c)) {
                    return Err(format!("parameter names can't contain {c:?}"));
                }
            }
            Ok(Json::String(s.to_string()))
        }
        Kind::Choice { options } => {
            let s = v.as_str().ok_or("expected one of the options")?;
            if !options.iter().any(|o| o == s) {
                return Err(format!("{s:?} isn't one of: {}", options.join(", ")));
            }
            Ok(Json::String(s.to_string()))
        }
        Kind::List | Kind::Lines => {
            let what = if matches!(kind, Kind::Lines) { "line" } else { "item" };
            let items = v.as_array().ok_or("expected a list")?;
            if items.len() > MAX_ITEMS {
                return Err(format!("more than {MAX_ITEMS} {what}s"));
            }
            for (i, item) in items.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| format!("{what} {} isn't text", i + 1))?;
                if s.trim().is_empty() {
                    return Err(format!("{what} {} is empty", i + 1));
                }
                if s.chars().count() > MAX_ITEM_LEN {
                    return Err(format!("{what} {} is longer than {MAX_ITEM_LEN} characters", i + 1));
                }
                if has_control(s) {
                    return Err(format!("{what} {} contains a line break or control character", i + 1));
                }
            }
            Ok(v.clone())
        }
    }
}

/// A `lines` entry `param_script` would skip (shown under that line).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LineHint {
    /// 0-based index into the list.
    pub index: usize,
    pub error: String,
}

/// `param_script`'s verdict on each line of a `lines` value (empty for other
/// types). These lines aren't an error — the script still runs and
/// `param_script` skips them with a warning — but the Scripts tab shows them.
pub fn line_hints(kind: &Kind, v: &Json) -> Vec<LineHint> {
    let (Kind::Lines, Some(items)) = (kind, v.as_array()) else { return Vec::new() };
    items
        .iter()
        .enumerate()
        .filter_map(|(index, l)| param_script::parse_line(l.as_str()?).err().map(|error| LineHint { index, error }))
        .collect()
}

/// The values a script gets, and why stored ones weren't used.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// Every declared setting, in schema order.
    pub values: Vec<(String, Json)>,
    /// key → why its stored value was ignored (the default is used).
    pub warnings: BTreeMap<String, String>,
    /// Stored keys the script doesn't declare (kept, not passed on).
    pub unknown: Vec<String>,
}

fn total_bytes(m: &Map<String, Json>) -> usize {
    serde_json::to_string(m).map_or(usize::MAX, |s| s.len())
}

/// The effective values: a valid stored value, else the default.
pub fn resolve(schema: &Schema, stored: Option<&Map<String, Json>>) -> Resolved {
    let empty = Map::new();
    let stored = stored.unwrap_or(&empty);
    let mut out = Resolved::default();
    let too_big = total_bytes(stored) > MAX_TOTAL_BYTES;
    for s in schema.settings.iter().filter(|s| !s.kind.is_button()) {
        let v = match stored.get(&s.key) {
            None | Some(Json::Null) => s.default.clone(),
            Some(_) if too_big => {
                out.warnings.insert(s.key.clone(), format!("this script's stored settings are over {} KiB", MAX_TOTAL_BYTES / 1024));
                s.default.clone()
            }
            Some(v) => match validate(&s.kind, v) {
                Ok(v) => v,
                Err(e) => {
                    out.warnings.insert(s.key.clone(), format!("stored value {} ignored: {e}", short_json(v)));
                    s.default.clone()
                }
            },
        };
        out.values.push((s.key.clone(), v));
    }
    out.unknown = stored.keys().filter(|k| schema.get(k).is_none_or(|s| s.kind.is_button())).cloned().collect();
    out
}

/// The settings whose effective value differs between two stored maps, with
/// the new value (declared order).
pub fn changed(schema: &Schema, before: Option<&Map<String, Json>>, after: Option<&Map<String, Json>>) -> Vec<(String, Json)> {
    let (a, b) = (resolve(schema, before), resolve(schema, after));
    a.values.into_iter().zip(b.values).filter(|(x, y)| x.1 != y.1).map(|(_, y)| y).collect()
}

fn short_json(v: &Json) -> String {
    let s = v.to_string();
    if s.chars().count() > 60 {
        format!("{}…", s.chars().take(60).collect::<String>())
    } else {
        s
    }
}

/// Edits from the Scripts tab, checked against the schema.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Check {
    /// key → what's wrong with its new value ("" = the settings as a whole).
    pub errors: BTreeMap<String, String>,
    /// key → `param_script` hints for a `lines` value.
    pub line_hints: BTreeMap<String, Vec<LineHint>>,
}

impl Check {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// One line per problem.
    pub fn message(&self) -> String {
        self.errors.iter().map(|(k, e)| if k.is_empty() { e.clone() } else { format!("{k}: {e}") }).collect::<Vec<_>>().join("\n")
    }
}

/// Apply `update` (key → new value, `null` = back to the default) to a copy
/// of `stored` and check it. Keys the schema doesn't declare can't be set;
/// stored keys `update` doesn't mention — including undeclared ones — are kept.
pub fn apply_update(schema: &Schema, stored: Option<&Map<String, Json>>, update: &Map<String, Json>) -> (Map<String, Json>, Check) {
    let mut out = stored.cloned().unwrap_or_default();
    let mut check = Check::default();
    for (k, v) in update {
        let Some(s) = schema.get(k) else {
            check.errors.insert(k.clone(), "this script has no such setting".into());
            continue;
        };
        if v.is_null() {
            out.remove(k);
            continue;
        }
        match validate(&s.kind, v) {
            Ok(v) => {
                let hints = line_hints(&s.kind, &v);
                if !hints.is_empty() {
                    check.line_hints.insert(k.clone(), hints);
                }
                out.insert(k.clone(), v);
            }
            Err(e) => {
                check.errors.insert(k.clone(), e);
            }
        }
    }
    if check.ok() && total_bytes(&out) > MAX_TOTAL_BYTES {
        check.errors.insert(String::new(), format!("these settings take more than {} KiB", MAX_TOTAL_BYTES / 1024));
    }
    (out, check)
}

// ---- handing values to the script ----------------------------------------------

pub(crate) fn json_to_lua(lua: &Lua, v: &Json) -> mlua::Result<Value> {
    Ok(match v {
        Json::Bool(b) => Value::Boolean(*b),
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(0.0)),
        Json::String(s) => Value::String(lua.create_string(s)?),
        Json::Array(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for item in items {
                t.raw_push(json_to_lua(lua, item)?)?;
            }
            t.set_readonly(true);
            Value::Table(t)
        }
        Json::Null | Json::Object(_) => Value::Nil,
    })
}

/// The read-only table `settings { … }` returns. Lists inside are read-only
/// too, and reading a key that isn't declared is an error (a typo would
/// otherwise silently be `nil`).
pub fn values_to_lua(lua: &Lua, values: &[(String, Json)]) -> mlua::Result<Table> {
    let t = lua.create_table_with_capacity(0, values.len())?;
    for (k, v) in values {
        t.raw_set(k.as_str(), json_to_lua(lua, v)?)?;
    }
    let meta = lua.create_table()?;
    meta.raw_set(
        "__index",
        lua.create_function(|_, (_, k): (Value, Value)| -> mlua::Result<()> {
            Err(mlua::Error::runtime(format!("no setting named {}", k.to_string().unwrap_or_default())))
        })?,
    )?;
    meta.raw_set("__metatable", "locked")?;
    meta.set_readonly(true);
    t.set_metatable(Some(meta))?;
    t.set_readonly(true);
    Ok(t)
}

// ---- the Scripts tab's view -------------------------------------------------------

/// Everything the Scripts tab needs to show one script's settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct View {
    pub file: String,
    /// `None`: no settings declared (or the script failed before declaring;
    /// see `error`) — the stored values are then shown read-only.
    pub schema: Option<Schema>,
    pub error: Option<String>,
    /// What's in the config for this script, as stored (including undeclared keys).
    pub stored: Map<String, Json>,
    /// The values the script gets (declared keys only).
    pub values: Map<String, Json>,
    /// key → why its stored value isn't used.
    pub warnings: BTreeMap<String, String>,
    /// key → `param_script` hints for the effective `lines` values.
    pub line_hints: BTreeMap<String, Vec<LineHint>>,
    /// Stored keys the script doesn't declare.
    pub unknown: Vec<String>,
}

impl View {
    pub fn build(file: &str, declared: &Declared, stored: Option<&Map<String, Json>>) -> View {
        let mut v = View {
            file: file.to_string(),
            error: declared.error.clone(),
            stored: stored.cloned().unwrap_or_default(),
            ..View::default()
        };
        if let Some(schema) = &declared.schema {
            let r = resolve(schema, stored);
            for (k, value) in &r.values {
                if let Some(s) = schema.get(k) {
                    let hints = line_hints(&s.kind, value);
                    if !hints.is_empty() {
                        v.line_hints.insert(k.clone(), hints);
                    }
                }
            }
            v.values = r.values.into_iter().collect();
            v.warnings = r.warnings;
            v.unknown = r.unknown;
            v.schema = Some((**schema).clone());
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(src: &str) -> Result<Schema, String> {
        let lua = Lua::new();
        let t: Table = lua.load(src).eval().map_err(|e| e.to_string())?;
        parse_schema(&t).map(|(s, _)| s)
    }

    fn map(v: Json) -> Map<String, Json> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn every_type_with_its_limits() {
        let s = schema(
            r##"return {
                { key = "on", type = "bool", label = "On", help = "h", group = "G", default = true },
                { key = "n", type = "number", min = 0, max = 10, step = 0.5, default = 2.5 },
                { key = "i", type = "number", integer = true, min = 1, max = 9, step = 1 },
                { key = "s", type = "string", max_length = 8, default = "abc" },
                { key = "c", type = "choice", options = { "x", "y" } },
                { key = "l", type = "list", default = { "a", "b" } },
                { key = "p", type = "lines", default = { "#A=1", "@sleep 5" } },
            }"##,
        )
        .unwrap();
        let keys: Vec<_> = s.settings.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["on", "n", "i", "s", "c", "l", "p"], "declaration order");
        assert_eq!(s.settings[0].label, "On");
        assert_eq!(s.settings[0].group.as_deref(), Some("G"));
        assert_eq!(s.settings[1].label, "n", "label defaults to the key");
        assert_eq!(s.settings[1].kind, Kind::Number { min: Some(0.0), max: Some(10.0), step: Some(0.5), integer: false });
        assert_eq!(s.settings[2].default, json!(1), "implicit default: min");
        assert_eq!(s.settings[3].kind, Kind::String { max_length: 8 });
        assert_eq!(s.settings[4].default, json!("x"), "implicit default: first option");
        assert_eq!(s.settings[5].default, json!(["a", "b"]));
        assert_eq!(s.settings[6].kind, Kind::Lines);
        // What the Scripts tab receives.
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j[1], json!({ "key": "n", "label": "n", "help": null, "group": null, "type": "number", "min": 0.0, "max": 10.0, "step": 0.5, "integer": false, "default": 2.5, "live": false }));
        assert_eq!(j[4]["options"], json!(["x", "y"]));
    }

    #[test]
    fn buttons_and_live_settings() {
        let lua = Lua::new();
        let t: Table = lua
            .load(
                r#"return {
                    { key = "name", type = "string", on_change = function() end },
                    { key = "n", type = "number", live = true },
                    { key = "slow", type = "bool" },
                    { key = "go", type = "button", label = "Go!", help = "h", group = "Test", on_click = function() end },
                }"#,
            )
            .eval()
            .unwrap();
        let (s, callbacks) = parse_schema(&t).unwrap();
        assert_eq!(callbacks.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["name", "go"]);
        assert_eq!(s.settings.iter().map(|s| s.live).collect::<Vec<_>>(), [true, true, false, true]);
        assert_eq!(s.settings[3].kind, Kind::Button);
        assert!(s.is_button("go") && !s.is_button("name"));
        let j = serde_json::to_value(&s).unwrap();
        assert_eq!(j[3], json!({ "key": "go", "label": "Go!", "help": "h", "group": "Test", "type": "button", "default": null, "live": true }));

        // A button has no value: not in what the script gets, can't be set.
        let r = resolve(&s, Some(&map(json!({ "go": 1, "n": 2 }))));
        assert_eq!(r.values.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["name", "n", "slow"]);
        assert_eq!(r.unknown, ["go"]);
        let (_, check) = apply_update(&s, None, &map(json!({ "go": true })));
        assert!(check.errors["go"].contains("no value"));

        // What changed, by effective value (a reset to the default that equals it isn't a change).
        let before = map(json!({ "name": "a", "n": 0 }));
        let after = map(json!({ "name": "b", "slow": false }));
        assert_eq!(changed(&s, Some(&before), Some(&after)), vec![("name".to_string(), json!("b"))]);
        assert!(changed(&s, Some(&before), Some(&before)).is_empty());
    }

    #[test]
    fn param_settings_hold_a_parameter_name() {
        let s = schema(r#"return { { key = "p", type = "param", default = "EyeClosed" }, { key = "q", type = "param" } }"#).unwrap();
        assert_eq!(s.settings[0].kind, Kind::Param);
        assert_eq!(s.settings[1].default, json!(""), "empty = none");
        assert_eq!(serde_json::to_value(&s).unwrap()[0]["type"], "param");
        for bad in ["/avatar/parameters/X", "a b", "x#", "x*"] {
            assert!(validate(&Kind::Param, &json!(bad)).is_err(), "{bad}");
        }
        assert!(validate(&Kind::Param, &json!("FT/v2/EyeClosed")).is_ok());
        assert!(schema(r#"return { { key = "p", type = "param", default = "a b" } }"#).unwrap_err().contains("can't contain"));
    }

    #[test]
    fn bad_buttons_and_callbacks_are_rejected() {
        for (src, needle) in [
            (r#"{ { key = "b", type = "button" } }"#, "needs `on_click"),
            (r#"{ { key = "b", type = "button", on_click = 1 } }"#, "on_click must be a function"),
            (r#"{ { key = "b", type = "button", on_click = function() end, default = 1 } }"#, "unknown field \"default\""),
            (r#"{ { key = "b", type = "button", on_click = function() end, live = true } }"#, "unknown field \"live\""),
            (r#"{ { key = "s", type = "string", on_click = function() end } }"#, "unknown field \"on_click\""),
            (r#"{ { key = "s", type = "string", on_change = "x" } }"#, "on_change must be a function"),
            (r#"{ { key = "s", type = "string", live = 1 } }"#, "live must be true or false"),
        ] {
            let e = schema(&format!("return {src}")).unwrap_err();
            assert!(e.contains(needle), "{src}: {e}");
        }
    }

    #[test]
    fn the_map_form_is_sorted_by_key() {
        let s = schema(r#"return { zeta = { type = "bool" }, alpha = { type = "list" }, mid = { type = "string", key = "mid" } }"#).unwrap();
        let keys: Vec<_> = s.settings.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys, ["alpha", "mid", "zeta"]);
        assert_eq!(schema("return {}").unwrap(), Schema::default());
    }

    #[test]
    fn bad_declarations_are_rejected() {
        for (src, needle) in [
            (r#"{ { type = "bool" } }"#, "missing `key`"),
            (r#"{ { key = "1x", type = "bool" } }"#, "invalid key"),
            (r#"{ { key = "a", type = "bool" }, { key = "a", type = "bool" } }"#, "declared twice"),
            (r#"{ { key = "a" } }"#, "missing `type`"),
            (r#"{ { key = "a", type = "colour" } }"#, "unknown type"),
            (r#"{ { key = "a", type = "bool", deafult = true } }"#, "unknown field \"deafult\""),
            (r#"{ { key = "a", type = "bool", min = 1 } }"#, "unknown field \"min\""),
            (r#"{ { key = "a", type = "bool", default = 1 } }"#, "default: expected true or false"),
            (r#"{ { key = "a", type = "number", min = 5, max = 1 } }"#, "greater than max"),
            (r#"{ { key = "a", type = "number", step = 0 } }"#, "step must be"),
            (r#"{ { key = "a", type = "number", integer = true, default = 1.5 } }"#, "whole number"),
            (r#"{ { key = "a", type = "number", max = 3, default = 4 } }"#, "at most 3"),
            (r#"{ { key = "a", type = "string", max_length = 2, default = "abc" } }"#, "longer than 2"),
            (r#"{ { key = "a", type = "string", max_length = 99999 } }"#, "max_length must be"),
            (r#"{ { key = "a", type = "choice" } }"#, "missing `options`"),
            (r#"{ { key = "a", type = "choice", options = {} } }"#, "1 to 64 options"),
            (r#"{ { key = "a", type = "choice", options = { "x", "x" } } }"#, "listed twice"),
            (r#"{ { key = "a", type = "choice", options = { "x" }, default = "y" } }"#, "isn't one of"),
            (r#"{ { key = "a", type = "list", default = { "ok", 3 } } }"#, "strings only"),
            (r#"{ { key = "a", type = "list", default = { "" } } }"#, "item 1 is empty"),
            (r#"{ { key = "a", type = "lines", default = { "x", n = 1 } } }"#, "no other keys"),
            (r#"{ { key = "a", type = "bool" }, b = { type = "bool" } }"#, "not both"),
            (r#"{ "a" }"#, "must be a table"),
            (r#"{ { key = "a", type = "bool", label = 3 } }"#, "label must be a string"),
        ] {
            let e = schema(&format!("return {src}")).unwrap_err();
            assert!(e.contains(needle), "{src}: {e}");
        }
        let many: Vec<String> = (0..=MAX_SETTINGS).map(|i| format!("{{ key = \"k{i}\", type = \"bool\" }}")).collect();
        assert!(schema(&format!("return {{ {} }}", many.join(","))).unwrap_err().contains("too many settings"));
        let ok: Vec<String> = (0..MAX_SETTINGS).map(|i| format!("{{ key = \"k{i}\", type = \"bool\" }}")).collect();
        assert_eq!(schema(&format!("return {{ {} }}", ok.join(","))).unwrap().settings.len(), MAX_SETTINGS);
        let long_list = format!("return {{ {{ key = \"a\", type = \"list\", default = {{ {} }} }} }}", vec!["\"x\""; MAX_ITEMS + 1].join(","));
        assert!(schema(&long_list).unwrap_err().contains("more than 1000"));
    }

    #[test]
    fn stored_values_are_validated_and_fall_back_to_the_default() {
        let s = schema(
            r#"return {
                { key = "on", type = "bool", default = true },
                { key = "n", type = "number", min = 0, max = 10, integer = true, default = 5 },
                { key = "s", type = "string", max_length = 4, default = "d" },
                { key = "c", type = "choice", options = { "x", "y" } },
                { key = "l", type = "list", default = { "a" } },
                { key = "p", type = "lines" },
            }"#,
        )
        .unwrap();
        let good = map(json!({ "on": false, "n": 7.0, "s": "abcd", "c": "y", "l": [], "p": ["#A=1"], "old": 1 }));
        let r = resolve(&s, Some(&good));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.values, vec![
            ("on".into(), json!(false)),
            ("n".into(), json!(7)),
            ("s".into(), json!("abcd")),
            ("c".into(), json!("y")),
            ("l".into(), json!([])),
            ("p".into(), json!(["#A=1"])),
        ]);
        assert_eq!(r.unknown, ["old"], "kept, not passed on");

        let bad = map(json!({ "on": "yes", "n": 11, "s": "toolong", "c": "z", "l": ["a\nb"], "p": "A=1" }));
        let r = resolve(&s, Some(&bad));
        let defaults: Vec<Json> = s.settings.iter().map(|s| s.default.clone()).collect();
        assert_eq!(r.values.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(), defaults);
        assert_eq!(r.warnings.len(), 6);
        assert!(r.warnings["n"].contains("at most 10"), "{}", r.warnings["n"]);
        assert!(r.warnings["c"].contains("isn't one of"));
        assert!(r.warnings["l"].contains("line break"));

        let n = map(json!({ "n": 2.5 }));
        assert!(resolve(&s, Some(&n)).warnings["n"].contains("whole number"));
        assert!(resolve(&s, None).warnings.is_empty());
        let huge = map(json!({ "l": vec!["x".repeat(200); 400] }));
        assert!(resolve(&s, Some(&huge)).warnings["l"].contains("over 64 KiB"));
    }

    #[test]
    fn updates_keep_unknown_keys_and_reset_with_null() {
        let s = schema(r#"return { { key = "a", type = "number", default = 1 }, { key = "p", type = "lines" } }"#).unwrap();
        let stored = map(json!({ "a": 3, "gone": ["kept"] }));
        let (out, check) = apply_update(&s, Some(&stored), &map(json!({ "p": ["A=1", "@sleep x"] })));
        assert!(check.ok());
        assert_eq!(Json::Object(out.clone()), json!({ "a": 3, "gone": ["kept"], "p": ["A=1", "@sleep x"] }));
        assert_eq!(check.line_hints["p"].len(), 1, "a hint, not an error");
        assert_eq!(check.line_hints["p"][0].index, 1);

        let (out, check) = apply_update(&s, Some(&out), &map(json!({ "a": null })));
        assert!(check.ok());
        assert!(!out.contains_key("a"), "back to the default");
        assert!(out.contains_key("gone"));

        let (_, check) = apply_update(&s, Some(&out), &map(json!({ "a": "x", "gone": 1 })));
        assert_eq!(check.errors.len(), 2);
        assert!(check.errors["gone"].contains("no such setting"));

        let (_, check) = apply_update(&s, None, &map(json!({ "p": vec!["x".repeat(200); 400] })));
        assert!(check.errors[""].contains("64 KiB"), "{check:?}");
    }

    #[test]
    fn line_hints_use_the_param_script_parser() {
        let hints = line_hints(&Kind::Lines, &json!(["A=1", "=2", "@sleep x", "#B"]));
        assert_eq!(hints.iter().map(|h| h.index).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(hints[1].error, param_script::parse_line("@sleep x").unwrap_err());
        assert!(line_hints(&Kind::List, &json!(["=2"])).is_empty());
    }
}
