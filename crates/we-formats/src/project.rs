//! `project.json`

use crate::Result;
use serde::Deserialize;
use std::path::Path;

/// The `project.json` of a workshop item.
#[derive(Debug, Clone, Deserialize)]
pub struct Project {
    pub title: Option<String>,
    /// "scene" | "video" | "web" (case varies in the wild).
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Entry file, e.g. `scene.json`, `index.html`, or a video file.
    pub file: Option<String>,
    pub preview: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl Project {
    /// Read a `project.json`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        // Some projects ship a UTF-8 BOM.
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        Ok(serde_json::from_slice(bytes)?)
    }

    /// The project type in lower case, empty when the file has none.
    pub fn kind_lower(&self) -> String {
        self.kind.as_deref().unwrap_or("").to_ascii_lowercase()
    }
}
