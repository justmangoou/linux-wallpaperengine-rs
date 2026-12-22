#![allow(dead_code)]
use std::collections::BTreeMap;
use std::path::PathBuf;

pub fn assets() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").ok()?);
    [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"]
        .iter()
        .map(|p| home.join(p).join("steamapps/common/wallpaper_engine/assets"))
        .find(|p| p.join("shaders").is_dir())
}

pub fn workshop_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    [".local/share/Steam", ".steam/steam"]
        .iter()
        .map(|p| home.join(p).join("steamapps/workshop/content/431960"))
        .filter(|p| p.is_dir())
        .collect()
}

/// Every `name` such that `shaders/<name>.vert|frag` exists (recursive), `HLSL/` excluded.
pub fn shader_names(assets: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else if p.extension().is_some_and(|x| x == "frag" || x == "vert") {
                out.push(p.strip_prefix(root).unwrap().with_extension("").to_string_lossy().into_owned());
            }
        }
    }
    let root = assets.join("shaders");
    let mut v = vec![];
    walk(&root, &root, &mut v);
    v.retain(|n| !n.starts_with("HLSL/"));
    v.sort();
    v.dedup();
    v
}

pub fn no_combos() -> BTreeMap<String, i32> {
    BTreeMap::new()
}

pub fn combos(c: &[(&str, i32)]) -> BTreeMap<String, i32> {
    c.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

/// Run `spirv-val` on a module (returns Err(message) on rejection; Ok(false) if tool missing).
pub fn spirv_val(words: &[u32], tag: &str) -> std::result::Result<bool, String> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let path = dir.join(format!("{}.spv", tag.replace('/', "_")));
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::write(&path, bytes).unwrap();
    match std::process::Command::new("spirv-val").arg("--target-env").arg("vulkan1.3").arg(&path).output() {
        Err(_) => Ok(false),
        Ok(o) if o.status.success() => Ok(true),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).into_owned()),
    }
}

/// `(member name -> Offset)` of the struct named `block` in a SPIR-V module.
pub fn spirv_member_offsets(words: &[u32], block: &str) -> BTreeMap<String, u32> {
    fn str_at(w: &[u32]) -> String {
        let bytes: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }
    let (mut struct_id, mut names, mut offs) = (None, BTreeMap::new(), BTreeMap::new());
    let mut i = 5;
    while i < words.len() {
        let (wc, op) = ((words[i] >> 16) as usize, words[i] & 0xffff);
        let ops = &words[i + 1..i + wc];
        match op {
            5 if str_at(&ops[1..]) == block => struct_id = Some(ops[0]), // OpName
            6 => {
                names.insert((ops[0], ops[1]), str_at(&ops[2..])); // OpMemberName
            }
            72 if ops[2] == 35 => {
                offs.insert((ops[0], ops[1]), ops[3]); // OpMemberDecorate Offset
            }
            _ => {}
        }
        i += wc;
    }
    let sid = struct_id.unwrap_or(u32::MAX);
    offs.iter().filter(|((s, _), _)| *s == sid).map(|((s, m), o)| (names[&(*s, *m)].clone(), *o)).collect()
}
