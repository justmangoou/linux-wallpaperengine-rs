//! Parsing of Wallpaper Engine's `// [COMBO] {json}` and `uniform ...; // {json}` annotations.

use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// A `// [COMBO] {...}` declaration.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ComboDecl {
    pub name: String,
    /// Integer default; `None` if absent or not an integer.
    pub default: Option<i32>,
    pub material: Option<String>,
    /// `"require": {"OTHER": 1, ...}` - only meaningful when these hold.
    pub require: BTreeMap<String, i32>,
    /// `"requireany": true`: any one requirement suffices instead of all.
    pub require_any: bool,
    /// Editor widget hint (`"type":"options"`), unused by the renderer.
    pub kind: Option<String>,
}

impl ComboDecl {
    /// Whether this combo's requirements hold under `combos` (names upper-case).
    /// A combo without requirements is always active.
    pub fn is_active(&self, combos: &BTreeMap<String, i32>) -> bool {
        if self.require.is_empty() {
            return true;
        }
        let holds = |(k, v): (&String, &i32)| combos.get(&k.to_ascii_uppercase()).copied().unwrap_or(0) == *v;
        if self.require_any {
            self.require.iter().any(holds)
        } else {
            self.require.iter().all(holds)
        }
    }
}

fn combo_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?m)^[ \t]*//[ \t]*\[COMBO\][ \t]*(\{.*\})[ \t]*\r?$").unwrap())
}

fn as_int(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n.as_i64().map(|x| x as i32),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as i32),
        _ => None,
    }
}

/// Parse every `// [COMBO] {json}` line in `source`.
pub fn parse_combo_decls(source: &str) -> Vec<ComboDecl> {
    let mut out = vec![];
    for cap in combo_re().captures_iter(source) {
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(&cap[1]) else { continue };
        let Some(name) = o.get("combo").and_then(Value::as_str) else { continue };
        out.push(ComboDecl {
            name: name.to_ascii_uppercase(),
            default: o.get("default").and_then(|d| if d.is_f64() && !d.is_i64() { None } else { as_int(d) }),
            material: o.get("material").and_then(Value::as_str).map(str::to_owned),
            require: o
                .get("require")
                .and_then(Value::as_object)
                .map(|r| r.iter().filter_map(|(k, v)| Some((k.clone(), as_int(v)?))).collect())
                .unwrap_or_default(),
            require_any: o.get("requireany").and_then(Value::as_bool).unwrap_or(false),
            kind: o.get("type").and_then(Value::as_str).map(str::to_owned),
        });
    }
    out
}

fn uniform_annot_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*uniform[ \t]+(?:(?:highp|mediump|lowp)[ \t]+)?\w+[ \t]+(\w+)[ \t]*(?:\[[^\]]*\])?[ \t]*;[ \t]*//[ \t]*(\{.*\})[ \t]*\r?$").unwrap()
    })
}

/// `name -> annotation object` for every annotated `uniform` line in `source`
/// (the last annotation for a name wins, as dead `#if` branches can redeclare).
pub fn parse_uniform_annotations(source: &str, into: &mut BTreeMap<String, Value>) {
    for cap in uniform_annot_re().captures_iter(source) {
        if let Ok(v @ Value::Object(_)) = serde_json::from_str::<Value>(&cap[2]) {
            into.insert(cap[1].to_string(), v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let src = r#"// [COMBO] {"material":"x","combo":"AMBIENTLIGHTING","default":1,"require":{"LIGHTING":1}}
// [COMBO] {"combo":"foo","type":"options"}
"#;
        let d = parse_combo_decls(src);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].default, Some(1));
        assert!(!d[0].is_active(&BTreeMap::new()));
        assert!(d[0].is_active(&BTreeMap::from([("LIGHTING".into(), 1)])));
        assert_eq!(d[1].name, "FOO");
        assert_eq!(d[1].default, None);
    }

    #[test]
    fn annotations() {
        let mut m = BTreeMap::new();
        parse_uniform_annotations(
            "uniform mediump vec3 color; // {\"material\":\"tint\",\"default\":\"1 0 0\"}\nuniform float a;\n",
            &mut m,
        );
        assert_eq!(m["color"]["material"], "tint");
        assert!(!m.contains_key("a"));
    }
}
