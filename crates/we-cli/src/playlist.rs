//! Wallpaper Engine playlists (`--playlist <name>`): read from the app's `config.json`, rotated on a timer.

use anyhow::{bail, Context, Result};
use rand::seq::SliceRandom;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// A playlist as the Wallpaper Engine config stores it.
#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub name: String,
    /// Project directories (all exist).
    pub items: Vec<PathBuf>,
    pub delay_minutes: u32,
    /// Only `timer` rotates (as upstream); other modes keep the first item.
    pub mode: String,
    pub random: bool,
}

/// `config.json` of the Wallpaper Engine install (`WE_CONFIG` overrides it, for tests).
pub fn config_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WE_CONFIG") {
        return Some(PathBuf::from(p));
    }
    we_scene::steam_roots().into_iter().map(|r| r.join("steamapps/common/wallpaper_engine/config.json")).find(|p| p.is_file())
}

/// Turn an item of a playlist (a Windows path on the machine that wrote the config, usually
/// `C:\...\431960\<id>\project.json`) into a project directory. Upstream only maps the path by dropping the drive and
/// flipping the slashes, which finds nothing on Linux; here the workshop id (the directory name) is looked up in the
/// Steam libraries when the mapped path does not exist.
pub fn resolve_item(raw: &str) -> Option<PathBuf> {
    let mut s = raw.strip_prefix("\\\\?\\").unwrap_or(raw).replace('\\', "/");
    if s.as_bytes().get(1) == Some(&b':') {
        s.drain(..2);
    }
    if !s.is_empty() && !s.starts_with('/') {
        s.insert(0, '/');
    }
    let mut path = PathBuf::from(&s);
    if path.is_file() {
        path.pop();
    }
    if path.join("project.json").is_file() {
        return Some(path);
    }
    // not there: the last directory name may be a workshop id
    let name = if s.ends_with(".json") { Path::new(&s).parent()?.file_name()? } else { Path::new(&s).file_name()? };
    we_scene::resolve_project(&name.to_string_lossy())
}

fn parse_one(v: &Value, fallback: &str) -> Option<Definition> {
    let name = v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or(fallback).to_string();
    if name.is_empty() {
        log::error!("playlist without a name skipped");
        return None;
    }
    let settings = v.get("settings");
    let get = |k: &str| settings.and_then(|s| s.get(k));
    let items: Vec<PathBuf> = v
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|raw| {
            let p = resolve_item(raw);
            if p.is_none() {
                log::error!("playlist {name}: item not found: {raw}");
            }
            p
        })
        .collect();
    if items.is_empty() {
        log::error!("playlist {name} skipped: no usable items");
        return None;
    }
    Some(Definition {
        name,
        items,
        delay_minutes: get("delay").and_then(Value::as_u64).unwrap_or(60).clamp(1, u32::MAX as u64) as u32,
        mode: get("mode").and_then(Value::as_str).unwrap_or("timer").to_string(),
        random: get("order").and_then(Value::as_str) == Some("random"),
    })
}

/// Every playlist of a config: the `general.playlists` list, and the ones attached to a selected wallpaper.
pub fn parse_config(json: &str) -> Result<Vec<Definition>> {
    let root: Value = serde_json::from_str(json).context("config.json")?;
    let user = root.get("steamuser").context("no steamuser section in config.json")?;
    let mut out = vec![];
    for p in user.pointer("/general/playlists").and_then(Value::as_array).into_iter().flatten() {
        out.extend(parse_one(p, ""));
    }
    for (key, entry) in user.pointer("/wallpaperconfig/selectedwallpapers").and_then(Value::as_object).into_iter().flatten() {
        if let Some(p) = entry.get("playlist") {
            out.extend(parse_one(p, key));
        }
    }
    Ok(out)
}

/// The playlist called `name` from the Wallpaper Engine config.
pub fn find(name: &str) -> Result<Definition> {
    let path = config_path().context("cannot find the Wallpaper Engine config.json (set WE_CONFIG to its path)")?;
    let text = std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let all = parse_config(&text)?;
    match all.iter().find(|d| d.name == name) {
        Some(d) => Ok(d.clone()),
        None => bail!(
            "playlist {name:?} not found in config.json (available: {})",
            all.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Where a playlist is now, and when it moves on.
pub struct Rotation {
    def: Definition,
    /// Item indices in play order (shuffled again at every wrap in `random` order).
    order: Vec<usize>,
    pos: usize,
    failed: HashSet<usize>,
    /// Seconds shown since the last change (only counted while painting, so a covered output waits).
    elapsed: f32,
}

impl Rotation {
    /// Starts at the first item, like upstream.
    pub fn new(def: Definition) -> Self {
        let mut order: Vec<usize> = (0..def.items.len()).collect();
        if def.random {
            order.shuffle(&mut rand::thread_rng());
        }
        let pos = order.iter().position(|&i| i == 0).unwrap_or(0);
        Self { def, order, pos, failed: HashSet::new(), elapsed: 0.0 }
    }

    pub fn current(&self) -> &Path {
        &self.def.items[self.order[self.pos]]
    }

    /// Count `dt` seconds of display; true when the next item is due.
    pub fn tick(&mut self, dt: f32) -> bool {
        if self.def.mode != "timer" || self.def.items.len() <= 1 {
            return false;
        }
        self.elapsed += dt.max(0.0);
        self.elapsed >= self.def.delay_minutes as f32 * 60.0
    }

    /// Move on to the next item that has not failed; false when there is none (the current one stays).
    pub fn advance(&mut self) -> bool {
        self.elapsed = 0.0;
        let n = self.order.len();
        let mut pos = self.pos;
        for _ in 0..n {
            pos = (pos + 1) % n;
            if pos == 0 && self.def.random {
                self.order.shuffle(&mut rand::thread_rng());
            }
            if !self.failed.contains(&self.order[pos]) {
                self.pos = pos;
                return true;
            }
        }
        false
    }

    /// The current item could not be shown: never pick it again.
    pub fn fail_current(&mut self) {
        self.failed.insert(self.order[self.pos]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path, id: &str) -> PathBuf {
        let d = root.join(id);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("project.json"), "{}").unwrap();
        d
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("we-playlist-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn items_resolve_windows_paths_and_plain_dirs() {
        let root = temp("items");
        let a = project(&root, "111");
        // a drive-letter path whose tail exists here
        let raw = format!("C:\\{}\\project.json", a.to_string_lossy().trim_start_matches('/').replace('/', "\\"));
        assert_eq!(resolve_item(&raw), Some(a.clone()));
        assert_eq!(resolve_item(a.to_str().unwrap()), Some(a));
        assert_eq!(resolve_item("C:\\nowhere\\424242424\\project.json"), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn config_lists_both_kinds_of_playlists() {
        let root = temp("config");
        let a = project(&root, "1");
        let b = project(&root, "2");
        let (pa, pb) = (a.to_str().unwrap().replace('\\', "/"), b.to_str().unwrap().replace('\\', "/"));
        let json = format!(
            r#"{{"steamuser":{{
              "general":{{"playlists":[{{"name":"day","items":["{pa}","{pb}","/missing/x"],"settings":{{"delay":5,"order":"random"}}}}]}},
              "wallpaperconfig":{{"selectedwallpapers":{{"DP-1":{{"playlist":{{"items":["{pb}"],"settings":{{"mode":"manual"}}}}}},"HDMI":{{}}}}}}
            }}}}"#
        );
        let all = parse_config(&json).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].name.as_str(), all[0].items.len(), all[0].delay_minutes, all[0].random), ("day", 2, 5, true));
        assert_eq!((all[1].name.as_str(), all[1].mode.as_str(), all[1].delay_minutes), ("DP-1", "manual", 60));
        assert!(parse_config("{}").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    fn def(n: usize, random: bool, mode: &str) -> Definition {
        Definition {
            name: "t".into(),
            items: (0..n).map(|i| PathBuf::from(format!("/p/{i}"))).collect(),
            delay_minutes: 1,
            mode: mode.into(),
            random,
        }
    }

    #[test]
    fn rotation_is_sequential_waits_its_delay_and_skips_failures() {
        let mut r = Rotation::new(def(3, false, "timer"));
        assert_eq!(r.current(), Path::new("/p/0"));
        assert!(!r.tick(59.0));
        assert!(r.tick(1.0));
        assert!(r.advance());
        assert_eq!(r.current(), Path::new("/p/1"));
        assert!(!r.tick(10.0), "the timer restarts after a change");
        r.advance();
        r.fail_current();
        assert!(r.advance());
        assert_eq!(r.current(), Path::new("/p/0"), "item 2 failed, wraps to 0");
        assert!(r.advance());
        assert_eq!(r.current(), Path::new("/p/1"));
        r.fail_current();
        r.advance();
        r.fail_current();
        assert!(!r.advance(), "all but the current failed");
    }

    #[test]
    fn single_items_and_other_modes_never_rotate_and_random_starts_at_the_first_item() {
        assert!(!Rotation::new(def(1, false, "timer")).tick(1e9));
        assert!(!Rotation::new(def(3, false, "manual")).tick(1e9));
        let mut r = Rotation::new(def(5, true, "timer"));
        assert_eq!(r.current(), Path::new("/p/0"));
        for _ in 0..20 {
            assert!(r.advance());
            assert!(r.current().starts_with("/p/"));
        }
    }
}
