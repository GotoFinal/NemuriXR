// Avatar parameter values and the type coercions scripts rely on.
//
// VRChat avatar parameters are bool, int or float. When a script sets one, the
// value is converted to the parameter's real type (as reported by VRChat's
// OSCQuery, or seen on OSC input).
use mlua::Value;
use serde::{Deserialize, Serialize};

/// The type of an avatar parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamType {
    Bool,
    Int,
    Float,
}

/// One OSC argument value for an avatar parameter.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum OscValue {
    Bool(bool),
    Int(i32),
    Float(f32),
}

impl OscValue {
    pub fn param_type(self) -> ParamType {
        match self {
            OscValue::Bool(_) => ParamType::Bool,
            OscValue::Int(_) => ParamType::Int,
            OscValue::Float(_) => ParamType::Float,
        }
    }

    /// Convert to another parameter type (bool ↔ 0/1, float → int truncates).
    pub fn convert(self, to: ParamType) -> OscValue {
        match (self, to) {
            (v, t) if v.param_type() == t => v,
            (OscValue::Bool(b), ParamType::Int) => OscValue::Int(b as i32),
            (OscValue::Bool(b), ParamType::Float) => OscValue::Float(if b { 1.0 } else { 0.0 }),
            (OscValue::Int(i), ParamType::Bool) => OscValue::Bool(i != 0),
            (OscValue::Int(i), ParamType::Float) => OscValue::Float(i as f32),
            (OscValue::Float(f), ParamType::Bool) => OscValue::Bool(f != 0.0),
            (OscValue::Float(f), ParamType::Int) => OscValue::Int(saturating_i32(f as f64)),
            (v, _) => v,
        }
    }

    /// Truthiness: bool as-is, int/float when > 0.
    pub fn is_true(self) -> bool {
        match self {
            OscValue::Bool(b) => b,
            OscValue::Int(i) => i > 0,
            OscValue::Float(f) => f > 0.0,
        }
    }

    /// The value a script sees (a Lua boolean or number).
    pub fn to_lua(self) -> Value {
        match self {
            OscValue::Bool(b) => Value::Boolean(b),
            OscValue::Int(i) => Value::Integer(i as i64),
            OscValue::Float(f) => Value::Number(f as f64),
        }
    }

    /// A script value as an OSC value of its own type (`None` for strings,
    /// tables, … — only booleans and numbers can be sent). Lua has one number
    /// type: a whole number is an int, anything else a float.
    pub fn from_lua(v: &Value) -> Option<OscValue> {
        match v {
            Value::Boolean(b) => Some(OscValue::Bool(*b)),
            Value::Integer(i) => Some(OscValue::Int(saturating_i32(*i as f64))),
            Value::Number(n) if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 => {
                Some(OscValue::Int(saturating_i32(*n)))
            }
            Value::Number(n) => Some(OscValue::Float(*n as f32)),
            _ => None,
        }
    }

    /// Coerce a script value to `ty`. Strings follow the param-script rules
    /// (`"true"`, `"1"`, `"1.0"` …); booleans and numbers convert numerically.
    pub fn coerce_lua(v: &Value, ty: ParamType) -> Option<OscValue> {
        if let Value::String(s) = v {
            return Some(from_param_str(&s.to_string_lossy(), ty));
        }
        OscValue::from_lua(v).map(|x| x.convert(ty))
    }
}

impl std::fmt::Display for OscValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OscValue::Bool(b) => write!(f, "{b}"),
            OscValue::Int(i) => write!(f, "{i}"),
            OscValue::Float(x) => write!(f, "{x}"),
        }
    }
}

impl std::fmt::Display for ParamType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ParamType::Bool => "bool",
            ParamType::Int => "int",
            ParamType::Float => "float",
        })
    }
}

fn saturating_i32(x: f64) -> i32 {
    if x.is_nan() {
        0
    } else {
        // `as` saturates (and truncates toward zero).
        x as i32
    }
}

/// Param-script bool: only `true`, `1` and `1.0` are true.
pub fn param_str_bool(s: &str) -> bool {
    s == "true" || s == "1" || s == "1.0"
}

/// Param-script number: `true` = 1, `false` = 0, else a number, else 0.
pub fn param_str_number(s: &str) -> f64 {
    match s {
        "true" => 1.0,
        "false" => 0.0,
        _ => s.parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(0.0),
    }
}

/// A param-script value string converted to `ty`.
pub fn from_param_str(s: &str, ty: ParamType) -> OscValue {
    match ty {
        ParamType::Bool => OscValue::Bool(param_str_bool(s)),
        ParamType::Int => OscValue::Int(saturating_i32(param_str_number(s))),
        ParamType::Float => OscValue::Float(param_str_number(s) as f32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn param_strings_follow_the_list_rules() {
        for t in ["true", "1", "1.0"] {
            assert_eq!(from_param_str(t, ParamType::Bool), OscValue::Bool(true), "{t}");
        }
        for f in ["false", "0", "2", "True", "yes", "", "1.00"] {
            assert_eq!(from_param_str(f, ParamType::Bool), OscValue::Bool(false), "{f}");
        }
        assert_eq!(from_param_str("true", ParamType::Int), OscValue::Int(1));
        assert_eq!(from_param_str("2.9", ParamType::Int), OscValue::Int(2), "truncates");
        assert_eq!(from_param_str("-2.9", ParamType::Int), OscValue::Int(-2));
        assert_eq!(from_param_str("abc", ParamType::Int), OscValue::Int(0));
        assert_eq!(from_param_str("0.25", ParamType::Float), OscValue::Float(0.25));
        assert_eq!(from_param_str("false", ParamType::Float), OscValue::Float(0.0));
        assert_eq!(from_param_str("1e99", ParamType::Int), OscValue::Int(i32::MAX), "saturates");
    }

    #[test]
    fn script_values_coerce_to_the_parameter_type() {
        let lua = mlua::Lua::new();
        let d = Value::Boolean(true);
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Int), Some(OscValue::Int(1)));
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Float), Some(OscValue::Float(1.0)));
        let d = Value::Integer(3);
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Bool), Some(OscValue::Bool(true)));
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Float), Some(OscValue::Float(3.0)));
        let d = Value::Number(0.7);
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Int), Some(OscValue::Int(0)));
        let d = Value::String(lua.create_string("1.0").unwrap());
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Bool), Some(OscValue::Bool(true)));
        let d = Value::Table(lua.create_table().unwrap());
        assert_eq!(OscValue::coerce_lua(&d, ParamType::Bool), None);
        assert_eq!(OscValue::coerce_lua(&Value::Nil, ParamType::Bool), None);
    }

    #[test]
    fn lua_numbers_keep_their_osc_type() {
        // A whole number is an int, anything else a float (Lua has one number type).
        assert_eq!(OscValue::from_lua(&Value::Integer(3)), Some(OscValue::Int(3)));
        assert_eq!(OscValue::from_lua(&Value::Number(3.0)), Some(OscValue::Int(3)));
        assert_eq!(OscValue::from_lua(&Value::Number(2.5)), Some(OscValue::Float(2.5)));
        assert_eq!(OscValue::from_lua(&Value::Number(f64::NAN)).map(|v| v.param_type()), Some(ParamType::Float));
        assert_eq!(OscValue::Int(2).to_lua(), Value::Integer(2));
        assert_eq!(OscValue::Bool(true).to_lua(), Value::Boolean(true));
    }

    #[test]
    fn truthiness_matches_is_true() {
        assert!(OscValue::Bool(true).is_true());
        assert!(!OscValue::Int(0).is_true());
        assert!(OscValue::Int(2).is_true());
        assert!(!OscValue::Float(-0.5).is_true());
        assert!(OscValue::Float(0.01).is_true());
    }
}
