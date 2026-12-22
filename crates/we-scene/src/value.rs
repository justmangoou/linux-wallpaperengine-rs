//! Dynamic values and user-bound settings (`{"user": "prop", "value": ...}`).

use serde_json::Value as Json;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i32),
    Float(f32),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    Str(String),
}

impl Value {
    pub fn as_bool(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Float(f) => *f as i32 != 0,
            Value::Str(s) => !s.is_empty() && s != "0" && s != "false",
            Value::Vec2(v) => v[0] as i32 != 0,
            Value::Vec3(v) => v[0] as i32 != 0,
            Value::Vec4(v) => v[0] as i32 != 0,
            Value::Null => false,
        }
    }

    pub fn as_f32(&self) -> f32 {
        match self {
            Value::Bool(b) => *b as i32 as f32,
            Value::Int(i) => *i as f32,
            Value::Float(f) => *f,
            Value::Vec2(v) => v[0],
            Value::Vec3(v) => v[0],
            Value::Vec4(v) => v[0],
            Value::Str(s) => s.trim().parse().unwrap_or(0.0),
            Value::Null => 0.0,
        }
    }

    pub fn as_vec2(&self) -> [f32; 2] {
        match self {
            Value::Vec2(v) => *v,
            Value::Vec3(v) => [v[0], v[1]],
            Value::Vec4(v) => [v[0], v[1]],
            o => [o.as_f32(); 2],
        }
    }

    pub fn as_vec3(&self) -> [f32; 3] {
        match self {
            Value::Vec3(v) => *v,
            Value::Vec2(v) => [v[0], v[1], 0.0],
            Value::Vec4(v) => [v[0], v[1], v[2]],
            o => [o.as_f32(); 3],
        }
    }

    pub fn as_vec4(&self) -> [f32; 4] {
        match self {
            Value::Vec4(v) => *v,
            Value::Vec3(v) => [v[0], v[1], v[2], 1.0],
            Value::Vec2(v) => [v[0], v[1], 0.0, 1.0],
            o => [o.as_f32(); 4],
        }
    }

    /// Same text as upstream's `DynamicValue::toString` (`std::to_string` => `%f`).
    pub fn to_dump_string(&self) -> String {
        let f = |x: f32| format!("{x:.6}");
        match self {
            Value::Float(x) => f(*x),
            Value::Int(i) => i.to_string(),
            Value::Bool(b) => (*b as i32).to_string(),
            Value::Vec2(v) => format!("{}, {}", f(v[0]), f(v[1])),
            Value::Vec3(v) => format!("{}, {}, {}", f(v[0]), f(v[1]), f(v[2])),
            Value::Vec4(v) => format!("{}, {}, {}, {}", f(v[0]), f(v[1]), f(v[2]), f(v[3])),
            Value::Str(s) => s.clone(),
            Value::Null => "Unknown conversion for dynamic value of type: 0".into(),
        }
    }

    pub fn parse(j: &Json, expect_color: bool) -> Value {
        match j {
            Json::String(s) => {
                let norm = s.replace(',', " ");
                let toks: Vec<&str> = norm.split_whitespace().collect();
                let nums: Vec<f32> = toks.iter().filter_map(|t| t.parse().ok()).collect();
                if expect_color {
                    if let Some(hex) = s.strip_prefix('#') {
                        if let Some(c) = parse_hex_color(hex) {
                            return c;
                        }
                    }
                    if nums.len() == toks.len() && nums.len() == 3 {
                        return Value::Vec4([nums[0], nums[1], nums[2], 1.0]);
                    }
                    if nums.len() == toks.len() && nums.len() == 4 {
                        return Value::Vec4([nums[0], nums[1], nums[2], nums[3]]);
                    }
                }
                match toks.len() {
                    1 => s.trim().parse::<f32>().map(Value::Float).unwrap_or_else(|_| Value::Str(s.clone())),
                    2 if nums.len() == 2 => Value::Vec2([nums[0], nums[1]]),
                    3 if nums.len() == 3 => Value::Vec3([nums[0], nums[1], nums[2]]),
                    n if n >= 4 && nums.len() >= 4 => Value::Vec4([nums[0], nums[1], nums[2], nums[3]]),
                    _ => Value::Str(s.clone()),
                }
            }
            Json::Number(n) => {
                if n.is_i64() || n.is_u64() {
                    Value::Int(n.as_i64().unwrap_or(0) as i32)
                } else {
                    Value::Float(n.as_f64().unwrap_or(0.0) as f32)
                }
            }
            Json::Bool(b) => Value::Bool(*b),
            _ => Value::Null,
        }
    }
}

fn parse_hex_color(hex: &str) -> Option<Value> {
    let h: String = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).chain("ff".chars()).collect(),
        4 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 => format!("{hex}ff"),
        8 => hex.to_string(),
        _ => return None,
    };
    let n = u32::from_str_radix(&h, 16).ok()?;
    let f = |shift: u32| ((n >> shift) & 0xff) as f32 / 255.0;
    Some(Value::Vec4([f(24), f(16), f(8), f(0)]))
}

/// Coerce a raw property value according to the property's declared `type`.
pub fn typed_property(ty: &str, raw: &Json) -> Value {
    match ty {
        "slider" => Value::Float(Value::parse(raw, false).as_f32()),
        "bool" => match raw {
            Json::String(s) => Value::Bool(s == "true" || s == "1"),
            other => Value::Bool(Value::parse(other, false).as_bool()),
        },
        "color" => Value::parse(raw, true),
        _ => Value::parse(raw, false),
    }
}

/// Current user-property values by name (defaults from `project.json`, plus CLI overrides).
pub type Properties = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq)]
pub struct UserBinding {
    pub name: String,
    /// `Some(c)`: the setting is a bool, true when the property equals `c`.
    pub condition: Option<String>,
}

/// A keyframed scalar (`"animation": {"c0": [...], "options": {...}}` on a shader constant), played from a script
/// (`thisObject.getAnimation().play()`).
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    /// (frame, value, outgoing slope per frame): cubic Hermite between keys, the slope from the bezier handle.
    pub keys: Vec<(f32, f32, f32)>,
    pub fps: f32,
    /// Frames.
    pub length: f32,
    /// `single` (hold the last value), `loop` or `mirror`.
    pub mode: String,
}

impl Animation {
    fn parse(j: &Json) -> Option<Self> {
        let keys: Vec<(f32, f32, f32)> = j
            .get("c0")?
            .as_array()?
            .iter()
            .filter_map(|k| {
                let f = |v: &Json| v.as_f64().map(|x| x as f32);
                let frame = f(k.get("frame")?)?;
                let value = f(k.get("value")?)?;
                let h = k.get("front");
                let (hx, hy) = (h.and_then(|h| f(h.get("x")?)).unwrap_or(1.0), h.and_then(|h| f(h.get("y")?)).unwrap_or(0.0));
                Some((frame, value, if hx.abs() > 1e-6 { hy / hx } else { 0.0 }))
            })
            .collect();
        if keys.is_empty() {
            return None;
        }
        let opt = j.get("options");
        let num = |k: &str, d: f32| opt.and_then(|o| o.get(k)).and_then(Json::as_f64).map_or(d, |x| x as f32);
        Some(Self {
            fps: num("fps", 30.0).max(1.0),
            length: num("length", keys.last().map_or(1.0, |k| k.0)).max(1.0),
            mode: opt.and_then(|o| o.get("mode")).and_then(Json::as_str).unwrap_or("loop").to_string(),
            keys,
        })
    }

    /// Value `seconds` after the animation started.
    pub fn at(&self, seconds: f32) -> f32 {
        let mut frame = seconds.max(0.0) * self.fps;
        match self.mode.as_str() {
            "single" => frame = frame.min(self.length),
            "mirror" => {
                let p = frame % (2.0 * self.length);
                frame = if p > self.length { 2.0 * self.length - p } else { p };
            }
            _ => frame %= self.length,
        }
        let k = &self.keys;
        if frame <= k[0].0 {
            return k[0].1;
        }
        for w in k.windows(2) {
            let (a, b) = (w[0], w[1]);
            if frame <= b.0 {
                let span = (b.0 - a.0).max(1e-6);
                let t = (frame - a.0) / span;
                // Hermite basis; slopes are per frame, the basis wants them per segment
                let (m0, m1) = (a.2 * span, b.2 * span);
                let (t2, t3) = (t * t, t * t * t);
                return (2.0 * t3 - 3.0 * t2 + 1.0) * a.1 + (t3 - 2.0 * t2 + t) * m0 + (-2.0 * t3 + 3.0 * t2) * b.1 + (t3 - t2) * m1;
            }
        }
        k[k.len() - 1].1
    }
}

/// A value that may be bound to a user property and/or driven by a script.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub value: Value,
    pub animation: Option<std::sync::Arc<Animation>>,
    pub user: Option<UserBinding>,
    pub script: Option<String>,
    /// Raw `scriptproperties` object of the script, if any.
    pub script_props: Option<Json>,
}

impl Setting {
    pub fn constant(v: Value) -> Self {
        Self { value: v, animation: None, user: None, script: None, script_props: None }
    }

    pub fn parse(j: &Json, props: &Properties, expect_color: bool) -> Setting {
        let mut script = None;
        let mut script_props = None;
        let mut user = None;
        let mut animation = None;
        let mut raw = j;
        if let Json::Object(o) = j {
            raw = o.get("value").unwrap_or(&Json::Null);
            animation = o.get("animation").and_then(Animation::parse).map(std::sync::Arc::new);
            if let Some(Json::String(s)) = o.get("script") {
                script = Some(s.clone());
                script_props = o.get("scriptproperties").cloned();
            }
            match o.get("user") {
                Some(Json::String(name)) => user = Some(UserBinding { name: name.clone(), condition: None }),
                Some(Json::Object(u)) => {
                    let name = u.get("name").and_then(Json::as_str);
                    let cond = u.get("condition").and_then(Json::as_str);
                    if let (Some(n), Some(c)) = (name, cond) {
                        user = Some(UserBinding { name: n.to_string(), condition: Some(c.to_string()) });
                    }
                }
                _ => {}
            }
        }
        let mut value = Value::parse(raw, expect_color);
        // Connected to a known property: it overrides the literal default.
        if let Some(b) = &user {
            if let Some(pv) = props.get(&b.name) {
                value = Self::apply(pv, b);
            } else {
                user = None.or(user); // unknown property: keep binding, literal default
            }
        }
        Setting { value, animation, user, script, script_props }
    }

    fn apply(pv: &Value, b: &UserBinding) -> Value {
        match &b.condition {
            Some(c) => Value::Bool(match pv {
                Value::Str(s) => s == c,
                Value::Bool(x) => (*x as i32).to_string() == *c || (if *x { "true" } else { "false" }) == c,
                Value::Int(i) => i.to_string() == *c,
                Value::Float(f) => c.parse::<f32>().is_ok_and(|x| (x - f).abs() < 1e-6),
                _ => false,
            }),
            None => pv.clone(),
        }
    }

    /// Re-evaluate against new property values (live property changes).
    pub fn resolve(&self, props: &Properties) -> Value {
        match &self.user {
            Some(b) => props.get(&b.name).map(|p| Self::apply(p, b)).unwrap_or_else(|| self.value.clone()),
            None => self.value.clone(),
        }
    }
}

/// Look up `key` in a JSON object and parse it as a [`Setting`] (default when absent).
pub fn setting(obj: &Json, key: &str, props: &Properties, default: Value) -> Setting {
    match obj.get(key) {
        Some(j) => Setting::parse(j, props, false),
        None => Setting::constant(default),
    }
}

pub fn color_setting(obj: &Json, key: &str, props: &Properties, default: Value) -> Setting {
    match obj.get(key) {
        Some(j) => Setting::parse(j, props, true),
        None => Setting::constant(default),
    }
}

#[cfg(test)]
mod animation_tests {
    use super::*;

    #[test]
    fn eases_between_keys_and_holds_in_single_mode() {
        let j: Json = serde_json::from_str(
            r#"{"c0":[{"frame":0,"value":1,"front":{"x":1,"y":0},"back":{"x":-1,"y":0}},
                      {"frame":15,"value":0,"front":{"x":1,"y":0},"back":{"x":-1,"y":0}}],
                "options":{"fps":15,"length":15,"mode":"single","startpaused":true}}"#,
        )
        .unwrap();
        let a = Animation::parse(&j).unwrap();
        assert_eq!(a.at(0.0), 1.0);
        assert!((a.at(0.5) - 0.5).abs() < 1e-4, "flat tangents: symmetric ease");
        assert!(a.at(0.25) > 0.5 && a.at(0.75) < 0.5);
        assert_eq!(a.at(1.0), 0.0);
        assert_eq!(a.at(7.0), 0.0, "single mode holds the last value");
        let setting = Setting::parse(&serde_json::json!({"value": 0, "animation": j}), &Properties::new(), false);
        assert!(setting.animation.is_some());
    }
}
