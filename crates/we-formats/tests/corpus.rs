//! Parses every `.pkg` (and every `.tex` inside) found in the local Steam install.
//! Skips silently when Wallpaper Engine content isn't present (e.g. CI).

use std::path::PathBuf;
use we_formats::{pkg::Package, tex::Texture};

fn workshop_dirs() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    [".steam/steam", ".local/share/Steam"]
        .iter()
        .map(|p| PathBuf::from(&home).join(p).join("steamapps/workshop/content/431960"))
        .filter(|p| p.is_dir())
        .collect()
}

#[test]
fn parse_all_local_packages_and_textures() {
    let (mut pkgs, mut texs) = (0, 0);
    for dir in workshop_dirs() {
        for item in std::fs::read_dir(dir).unwrap().flatten() {
            for f in std::fs::read_dir(item.path()).into_iter().flatten().flatten() {
                if f.path().extension().is_some_and(|e| e == "pkg") {
                    let pkg = Package::open(f.path()).unwrap_or_else(|e| panic!("{:?}: {e}", f.path()));
                    pkgs += 1;
                    for e in pkg.entries.iter().filter(|e| e.name.ends_with(".tex")) {
                        let data = pkg.read(&e.name).unwrap();
                        Texture::parse(&data).unwrap_or_else(|er| panic!("{:?}:{}: {er}", f.path(), e.name));
                        texs += 1;
                    }
                }
            }
        }
    }
    eprintln!("parsed {pkgs} packages, {texs} textures");
}
