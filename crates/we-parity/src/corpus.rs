use std::path::PathBuf;
use we_formats::project::Project;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Item {
    pub id: String,
    pub dir: PathBuf,
    pub title: String,
    pub kind: String,
}

/// Every installed workshop item with a readable `project.json`.
pub fn discover() -> Vec<Item> {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for root in we_scene::steam_roots() {
        let dir = root.join("steamapps/workshop/content/431960");
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Ok(p) = Project::load(e.path().join("project.json")) {
                out.push(Item { id, dir: e.path(), title: p.title.clone().unwrap_or_default(), kind: p.kind_lower() });
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
