//! `cargo run -p we-shader --example compile -- genericimage4 frag COMBO=1 ... [--glsl] [--assets DIR]`
//! Compiles one stage and prints the reflected interface (or the final GLSL with `--glsl`).

use std::collections::BTreeMap;
use we_shader::{compile, DirSource, Stage};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut assets = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".local/share/Steam/steamapps/common/wallpaper_engine/assets");
    let mut show_glsl = false;
    args.retain(|a| {
        if a == "--glsl" {
            show_glsl = true;
            false
        } else {
            true
        }
    });
    if let Some(i) = args.iter().position(|a| a == "--assets") {
        assets = args[i + 1].clone().into();
        args.drain(i..i + 2);
    }
    if args.len() < 2 {
        eprintln!("usage: compile <name> <vert|frag> [COMBO=N ...] [--glsl] [--assets DIR]");
        std::process::exit(2);
    }
    let stage = if args[1] == "vert" { Stage::Vertex } else { Stage::Fragment };
    let combos: BTreeMap<String, i32> = args[2..]
        .iter()
        .filter_map(|a| a.split_once('=').map(|(k, v)| (k.to_string(), v.parse().expect("combo value must be int"))))
        .collect();
    match compile(&DirSource(assets), &args[0], stage, &combos) {
        Err(e) => {
            if let (true, we_shader::Error::Compile { glsl, .. }) = (show_glsl, &e) {
                println!("{glsl}");
            }
            eprintln!("{e}");
            std::process::exit(1);
        }
        Ok(c) => {
            if show_glsl {
                println!("{}", c.glsl);
                return;
            }
            println!("spirv: {} words | ubo: {} bytes", c.spirv.len(), c.ubo_size);
            println!("combos: {:?}", c.combos);
            for a in &c.attributes {
                println!("attribute  loc {:>2}  {} {}", a.location, a.ty, a.name);
            }
            for v in &c.varyings {
                println!("varying    loc {:>2}  {} {}", v.location, v.ty, v.name);
            }
            for s in &c.samplers {
                println!("sampler    bind {:>2}  {} {} default={:?} combo={:?}", 2 + s.index, s.ty, s.name, s.default_texture, s.combo);
            }
            for u in &c.uniforms {
                println!(
                    "uniform    off {:>4} size {:>4}  {}{} {}  material={:?} default={}",
                    u.offset,
                    u.size,
                    u.ty,
                    u.array_len.map(|n| format!("[{n}]")).unwrap_or_default(),
                    u.name,
                    u.material,
                    u.default.as_ref().map(|d| d.to_string()).unwrap_or_default()
                );
            }
        }
    }
}
