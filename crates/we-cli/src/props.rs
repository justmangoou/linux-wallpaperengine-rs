//! User properties kept per wallpaper in `<config dir>/linux-wallpaperengine-rs/properties/<id>.json`
//! (a flat `{"name": value}` object). They are applied under any `--set-property` given on the command line,
//! and a running wallpaper picks up changes to the file within about a second.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The properties file of the wallpaper in `dir` (named after its directory, i.e. the workshop id).
pub fn file_for(dir: &Path) -> Option<PathBuf> {
    let name: String =
        dir.file_name()?.to_string_lossy().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    Some(dirs::config_dir()?.join("linux-wallpaperengine-rs").join("properties").join(format!("{name}.json")))
}

fn text_of(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Saved properties as `(name, value)` pairs, in name order. A missing or unreadable file is no properties.
pub fn load(file: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(file) else { return vec![] };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(serde_json::Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), text_of(v))).collect(),
        Ok(_) => {
            log::warn!("{}: expected a JSON object, ignored", file.display());
            vec![]
        }
        Err(e) => {
            log::warn!("{}: {e}, ignored", file.display());
            vec![]
        }
    }
}

/// Saved properties with `cli` pairs on top (the command line wins).
pub fn merged(file: Option<&Path>, cli: &[(String, String)]) -> Vec<(String, String)> {
    let mut out = file.map(load).unwrap_or_default();
    out.extend(cli.iter().cloned());
    out
}

/// Add or change properties in the file (atomic write).
pub fn set(file: &Path, pairs: &[(String, String)]) -> std::io::Result<()> {
    let mut all: std::collections::BTreeMap<String, String> = load(file).into_iter().collect();
    all.extend(pairs.iter().cloned());
    let json: serde_json::Map<String, serde_json::Value> = all.into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&serde_json::Value::Object(json))?)?;
    std::fs::rename(&tmp, file)
}

/// Modification time, `None` when the file does not exist.
pub fn stamp(file: &Path) -> Option<SystemTime> {
    std::fs::metadata(file).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("we-props-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("p.json")
    }

    #[test]
    fn missing_file_is_empty_and_set_creates_it() {
        let f = temp("a");
        assert!(load(&f).is_empty());
        set(&f, &[("speed".into(), "2".into()), ("color".into(), "1 0 0".into())]).unwrap();
        set(&f, &[("speed".into(), "3".into())]).unwrap();
        let got = load(&f);
        assert_eq!(got, [("color".into(), "1 0 0".into()), ("speed".into(), "3".into())]);
        std::fs::remove_dir_all(f.parent().unwrap()).unwrap();
    }

    #[test]
    fn json_values_become_text_and_cli_wins() {
        let f = temp("b");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(&f, r#"{"on": true, "n": 2.5, "s": "x"}"#).unwrap();
        assert_eq!(load(&f), [("n".into(), "2.5".into()), ("on".into(), "true".into()), ("s".into(), "x".into())]);
        let m = merged(Some(&f), &[("n".into(), "9".into())]);
        assert_eq!(m.last().unwrap(), &("n".to_string(), "9".to_string()));
        std::fs::write(&f, "not json").unwrap();
        assert!(load(&f).is_empty());
        std::fs::remove_dir_all(f.parent().unwrap()).unwrap();
    }
}
