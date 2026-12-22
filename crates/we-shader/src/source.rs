//! Where shader text comes from: a directory, an in-memory map (e.g. files extracted from a
//! `.pkg`), or a stack of those (wallpaper package first, then the global `assets/` dir).

use std::collections::HashMap;
use std::path::PathBuf;

/// Read-only virtual file system. Paths are slash-separated and relative to the asset root,
/// e.g. `"shaders/genericimage4.frag"` or `"shaders/effects/blend.vert"`.
pub trait ShaderSource {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

/// Files under a directory (typically Wallpaper Engine's `assets/`).
pub struct DirSource(pub PathBuf);

impl ShaderSource for DirSource {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        if path.split('/').any(|c| c == "..") {
            return None;
        }
        std::fs::read(self.0.join(path)).ok()
    }
}

/// In-memory files, keyed by path.
#[derive(Default)]
pub struct MapSource(pub HashMap<String, Vec<u8>>);

impl ShaderSource for MapSource {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.0.get(path).cloned()
    }
}

/// First layer that has the file wins (put the wallpaper's own files first).
#[derive(Default)]
pub struct LayeredSource(pub Vec<Box<dyn ShaderSource>>);

impl LayeredSource {
    pub fn new(layers: Vec<Box<dyn ShaderSource>>) -> Self {
        Self(layers)
    }
}

impl ShaderSource for LayeredSource {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.0.iter().find_map(|l| l.read(path))
    }
}
