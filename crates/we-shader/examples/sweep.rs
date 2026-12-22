//! Compile every shader pair under assets/shaders with default combos and list failures.
use std::collections::BTreeMap;
use we_shader::*;

fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, root, out);
        } else if p.extension().is_some_and(|x| x == "frag" || x == "vert") {
            let rel = p.strip_prefix(root).unwrap().with_extension("");
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

fn main() {
    let assets =
        std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".local/share/Steam/steamapps/common/wallpaper_engine/assets");
    let root = assets.join("shaders");
    let mut names = vec![];
    walk(&root, &root, &mut names);
    names.sort();
    names.dedup();
    let src = DirSource(assets);
    let (mut ok, mut bad) = (0, 0);
    for n in &names {
        for st in [Stage::Vertex, Stage::Fragment] {
            match compile(&src, n, st, &BTreeMap::new()) {
                Ok(_) => ok += 1,
                Err(Error::NotFound(_)) => {}
                Err(e) => {
                    bad += 1;
                    let msg = e.to_string();
                    println!("FAIL {n}.{} : {}", st.extension(), msg.lines().take(4).collect::<Vec<_>>().join(" | "));
                }
            }
        }
    }
    println!("ok={ok} fail={bad}");
}
