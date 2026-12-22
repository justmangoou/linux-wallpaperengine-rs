//! Layered read-only filesystem, mirroring upstream's mount order:
//! project directory, its `scene.pkg`/`gifscene.pkg`, then the global `assets` dir.

use crate::{Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use we_formats::pkg::Package;

enum Layer {
    Dir(PathBuf),
    Pkg { pkg: Package, lower: HashMap<String, String> },
}

#[derive(Default)]
pub struct Vfs {
    layers: Vec<Layer>,
    /// Generated files (e.g. the material of a text object); consulted before every layer.
    memory: std::cell::RefCell<HashMap<String, Vec<u8>>>,
}

impl Vfs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mount_dir(&mut self, dir: impl Into<PathBuf>) {
        self.layers.push(Layer::Dir(dir.into()));
    }

    pub fn mount_pkg(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let pkg = Package::open(path)?;
        let lower = pkg.entries.iter().map(|e| (e.name.to_ascii_lowercase(), e.name.clone())).collect();
        self.layers.push(Layer::Pkg { pkg, lower });
        Ok(())
    }

    /// Mount a workshop project the way upstream does, then the global assets directory.
    pub fn for_project(project_dir: &Path, assets_dir: Option<&Path>) -> Result<Self> {
        let mut v = Self::new();
        v.mount_dir(project_dir);
        for pkg in ["scene.pkg", "gifscene.pkg"] {
            let p = project_dir.join(pkg);
            if p.is_file() {
                v.mount_pkg(p)?;
            }
        }
        if let Some(a) = assets_dir {
            v.mount_dir(a);
        }
        Ok(v)
    }

    /// Add a generated file that shadows anything on disk.
    pub fn insert_memory(&self, path: &str, bytes: Vec<u8>) {
        self.memory.borrow_mut().insert(path.trim_start_matches('/').to_string(), bytes);
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let path = path.trim_start_matches('/');
        if let Some(b) = self.memory.borrow().get(path) {
            return Ok(b.clone());
        }
        for l in &self.layers {
            match l {
                Layer::Dir(d) => {
                    if let Ok(b) = std::fs::read(d.join(path)) {
                        return Ok(b);
                    }
                }
                Layer::Pkg { pkg, lower } => {
                    if let Ok(b) = pkg.read(path) {
                        return Ok(b);
                    }
                    if let Some(real) = lower.get(&path.to_ascii_lowercase()) {
                        if let Ok(b) = pkg.read(real) {
                            return Ok(b);
                        }
                    }
                }
            }
        }
        Err(Error::NotFound(path.to_string()))
    }

    /// The file (and byte range inside it) behind `path`, for streaming big files such as sounds instead of reading
    /// them. `None` for generated files and when the path does not exist.
    pub fn file_range(&self, path: &str) -> Option<(std::fs::File, u64, u64)> {
        let path = path.trim_start_matches('/');
        if self.memory.borrow().contains_key(path) {
            return None;
        }
        for l in &self.layers {
            match l {
                Layer::Dir(d) => {
                    if let Ok(f) = std::fs::File::open(d.join(path)) {
                        let len = f.metadata().ok().filter(|m| m.is_file())?.len();
                        return Some((f, 0, len));
                    }
                }
                Layer::Pkg { pkg, lower } => {
                    if let Some(r) = pkg.locate(path) {
                        return Some(r);
                    }
                    if let Some(r) = lower.get(&path.to_ascii_lowercase()).and_then(|real| pkg.locate(real)) {
                        return Some(r);
                    }
                }
            }
        }
        None
    }

    pub fn exists(&self, path: &str) -> bool {
        self.read(path).is_ok()
    }

    pub fn read_string(&self, path: &str) -> Result<String> {
        let b = self.read(path)?;
        let b = b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b);
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    pub fn read_json(&self, path: &str) -> Result<serde_json::Value> {
        let s = self.read_string(path)?;
        serde_json::from_str(&s).map_err(|e| Error::Parse(path.to_string(), e.to_string()))
    }

    /// Texture lookup: `materials/<name>.tex`.
    pub fn read_texture(&self, name: &str) -> Result<Vec<u8>> {
        self.read(&format!("materials/{name}.tex"))
    }
}

/// Steam library roots Wallpaper Engine may live under (same list as upstream).
pub fn steam_roots() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    [".steam/steam", ".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam", "snap/steam/common/.local/share/Steam"]
        .iter()
        .map(|p| home.join(p))
        .filter(|p| p.is_dir())
        .collect()
}

/// The global Wallpaper Engine `assets` directory, if installed.
pub fn default_assets_dir() -> Option<PathBuf> {
    steam_roots().into_iter().map(|r| r.join("steamapps/common/wallpaper_engine/assets")).find(|p| p.is_dir())
}

/// Resolve a workshop id or a path to a project directory.
pub fn resolve_project(id_or_path: &str) -> Option<PathBuf> {
    let p = PathBuf::from(id_or_path);
    if p.join("project.json").is_file() {
        return Some(p);
    }
    steam_roots()
        .into_iter()
        .map(|r| r.join("steamapps/workshop/content/431960").join(id_or_path))
        .find(|p| p.join("project.json").is_file())
}
