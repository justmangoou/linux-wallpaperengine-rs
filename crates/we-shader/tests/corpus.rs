//! Compiles the real Wallpaper Engine shaders. Skips cleanly without the Steam assets.

mod common;
use common::*;
use we_formats::pkg::Package;
use we_shader::*;

/// Shaders that legitimately fail with default combos / on our target, with the reason.
/// (`HLSL/*` is excluded from the sweep entirely: those are real HLSL, not the GLSL dialect.)
const KNOWN_FAILURES: &[(&str, Stage, &str)] = &[
    ("editorpaintbrush", Stage::Fragment, "HLSL implicit vec4->vec3 truncation (editor-only shader)"),
    ("puppettexturechannels", Stage::Fragment, "HLSL implicit vec4->vec3 truncation (editor-only shader)"),
    ("puppettexturechannels", Stage::Vertex, "needs combo BLENDROWCOUNT (array size); compiles with BLENDROWCOUNT=4"),
    ("fur4", Stage::Fragment, "needs combo TEX8FORMAT (set by the engine from the bound texture format)"),
];

#[test]
fn every_asset_shader_compiles_with_default_combos() {
    let Some(assets) = assets() else { return eprintln!("skip: no Wallpaper Engine assets") };
    let names = shader_names(&assets);
    let src = DirSource(assets);
    let (mut ok, mut unexpected, mut unexpectedly_ok) = (0, vec![], vec![]);
    for n in &names {
        for st in [Stage::Vertex, Stage::Fragment] {
            let known = KNOWN_FAILURES.iter().any(|(k, s, _)| k == n && *s == st);
            match compile(&src, n, st, &no_combos()) {
                Ok(c) => {
                    ok += 1;
                    if known {
                        unexpectedly_ok.push(format!("{n}.{}", st.extension()));
                    }
                    if let Err(e) = spirv_val(&c.spirv, &format!("{n}.{}", st.extension())) {
                        unexpected.push(format!("{n}.{} spirv-val: {e}", st.extension()))
                    }
                }
                Err(Error::NotFound(_)) => {}
                Err(e) if known => eprintln!("known failure {n}.{}: {}", st.extension(), e.to_string().lines().nth(1).unwrap_or("")),
                Err(e) => {
                    unexpected.push(format!("{n}.{}: {}", st.extension(), e.to_string().lines().take(3).collect::<Vec<_>>().join(" | ")))
                }
            }
        }
    }
    eprintln!("compiled {ok} stages OK across {} shaders", names.len());
    assert!(unexpected.is_empty(), "unexpected failures:\n{}", unexpected.join("\n"));
    assert!(unexpectedly_ok.is_empty(), "stale KNOWN_FAILURES entries: {unexpectedly_ok:?}");
}

#[test]
fn known_failures_compile_when_combos_are_supplied() {
    let Some(assets) = assets() else { return };
    let src = DirSource(assets);
    compile(&src, "puppettexturechannels", Stage::Vertex, &combos(&[("BLENDROWCOUNT", 4)])).unwrap();
    for f in [0, 9] {
        compile(&src, "fur4", Stage::Fragment, &combos(&[("TEX8FORMAT", f)])).unwrap();
    }
}

/// Regression for the Lofi Cafe upstream bug: includes hoisted out of `#if SOFTBLENDING` left
/// `SOFTBLEND_DEPTH_SAMPLER` undeclared. Both combo values must compile, for both particle kinds.
#[test]
fn softblending_particles_compile_with_combo_0_and_1() {
    let Some(assets) = assets() else { return };
    let src = DirSource(assets);
    for name in ["genericparticle", "genericropeparticle"] {
        for sb in [0, 1] {
            let p =
                compile_program(&src, name, &combos(&[("SOFTBLENDING", sb)])).unwrap_or_else(|e| panic!("{name} SOFTBLENDING={sb}: {e}"));
            let has_depth = p.fragment.samplers.iter().find(|s| s.default_texture.as_deref() == Some("_rt_FullDepthBuffer"));
            assert_eq!(has_depth.is_some(), sb == 1, "{name} SOFTBLENDING={sb}");
            assert_eq!(p.fragment.glsl.contains("ComputeSoftBlend"), sb == 1);
            if let Some(s) = has_depth {
                assert_eq!(s.name, "g_Texture2");
                assert!(p.fragment.glsl.contains("binding = 4) uniform sampler2D g_Texture2"));
            }
            for c in [&p.vertex, &p.fragment] {
                spirv_val(&c.spirv, &format!("{name}_sb{sb}_{:?}", c.stage)).unwrap();
            }
        }
    }
}

#[test]
fn image_shader_with_non_default_combos() {
    let Some(assets) = assets() else { return };
    let src = DirSource(assets);
    let p = compile_program(&src, "genericimage4", &combos(&[("LIGHTING", 1), ("REFLECTION", 1), ("VERTEXCOLOR", 1), ("PBRMASKS", 1)]))
        .unwrap();
    assert_eq!(p.vertex.combos["LIGHTING"], 1);
    // fragment declares v_TexCoord as vec4 with PBRMASKS: the vertex stage must have been widened
    let vt = |c: &Compiled| c.varyings.iter().find(|v| v.name == "v_TexCoord").map(|v| (v.ty.clone(), v.location));
    assert_eq!(vt(&p.vertex), vt(&p.fragment));
    assert_eq!(vt(&p.fragment).unwrap().0, "vec4");
    // without PBRMASKS it is a vec2
    let q = compile_program(&src, "genericimage4", &no_combos()).unwrap();
    assert_eq!(vt(&q.fragment).unwrap().0, "vec2");
    // user combos beat defaults, names are case-insensitive
    let r = compile(&src, "genericimage4", Stage::Fragment, &combos(&[("fog", 0)])).unwrap();
    assert_eq!(r.combos["FOG"], 0);
}

#[test]
fn varying_interface_matches_between_stages_for_all_shader_pairs() {
    let Some(assets) = assets() else { return };
    let src = DirSource(assets.clone());
    let mut checked = 0;
    for n in shader_names(&assets) {
        let Ok(p) = compile_program(&src, &n, &no_combos()) else { continue };
        for f in &p.fragment.varyings {
            if let Some(v) = p.vertex.varyings.iter().find(|v| v.name == f.name) {
                assert_eq!((&v.ty, v.location), (&f.ty, f.location), "{n}: varying {}", f.name);
                checked += 1;
            }
        }
    }
    assert!(checked > 100, "only {checked} varyings compared");
}

#[test]
fn std140_offsets_match_the_spirv() {
    let Some(assets) = assets() else { return };
    let src = DirSource(assets);
    let mut checked = 0;
    for (n, cb) in [
        ("genericimage4", no_combos()),
        ("genericparticle", no_combos()),
        ("fur4", combos(&[("TEX8FORMAT", 0)])),
        ("blur_h_bloom", no_combos()),
    ] {
        let p = compile_program(&src, n, &cb).unwrap();
        for (c, block) in [(&p.vertex, "VsGlobals"), (&p.fragment, "FsGlobals")] {
            let offs = spirv_member_offsets(&c.spirv, block);
            assert_eq!(offs.len(), c.uniforms.len(), "{n} {block}");
            for u in &c.uniforms {
                assert_eq!(offs[&u.name], u.offset, "{n} {block}.{}", u.name);
                checked += 1;
            }
        }
    }
    assert!(checked > 20);
}

/// Third-party workshop effects that rely on HLSL implicit conversions / builtin redefinition.
const KNOWN_PACKAGE_FAILURES: &[(&str, &str)] = &[
    ("effects/pixelate", "vec2 * vec4 (HLSL implicit vector truncation)"),
    ("effects/halftone", "redefines builtin `float mod(float, float)`; glslang rejects the precision mismatch"),
    ("effects/sharpen_filter", "`float mask = texSample2D(...)` (vec4 -> float truncation)"),
    ("effects/blur_gaussian", "`int i = -iterations` from a float uniform (HLSL implicit float -> int)"),
    ("effects/contrast_based_sharpness", "float assigned to vec2 (HLSL scalar broadcast)"),
];

#[test]
fn per_wallpaper_package_shaders_compile() {
    let Some(assets) = assets() else { return };
    let (mut ok, mut failures, mut pkgs) = (0, vec![], 0);
    for dir in workshop_dirs() {
        for item in std::fs::read_dir(dir).unwrap().flatten() {
            for f in std::fs::read_dir(item.path()).into_iter().flatten().flatten() {
                if f.path().extension().is_none_or(|e| e != "pkg") {
                    continue;
                }
                let Ok(pkg) = Package::open(f.path()) else { continue };
                pkgs += 1;
                let names: std::collections::BTreeSet<String> = pkg
                    .entries
                    .iter()
                    .filter_map(|e| {
                        e.name
                            .strip_prefix("shaders/")?
                            .strip_suffix(".frag")
                            .or_else(|| e.name.strip_prefix("shaders/")?.strip_suffix(".vert"))
                            .map(str::to_owned)
                    })
                    .collect();
                struct Layers(Package, DirSource);
                impl ShaderSource for Layers {
                    fn read(&self, p: &str) -> Option<Vec<u8>> {
                        self.0.read(p).ok().or_else(|| self.1.read(p))
                    }
                }
                let src = Layers(pkg, DirSource(assets.clone()));
                for n in names {
                    match compile_program(&src, &n, &no_combos()) {
                        Ok(p) => {
                            ok += 1;
                            for c in [&p.vertex, &p.fragment] {
                                if let Err(e) = spirv_val(&c.spirv, &format!("pkg_{n}_{:?}", c.stage)) {
                                    failures.push(format!("{} {n}: spirv-val {e}", item.file_name().to_string_lossy()));
                                }
                            }
                        }
                        Err(e) if KNOWN_PACKAGE_FAILURES.iter().any(|(k, _)| n.ends_with(k)) => {
                            eprintln!("known package failure {n}: {}", e.to_string().lines().nth(1).unwrap_or("").trim());
                        }
                        Err(e) => failures.push(format!(
                            "{} {n}: {}",
                            item.file_name().to_string_lossy(),
                            e.to_string().lines().take(3).collect::<Vec<_>>().join(" | ")
                        )),
                    }
                }
            }
        }
    }
    eprintln!("{pkgs} packages: {ok} shader programs compiled, {} failed", failures.len());
    for f in &failures {
        eprintln!("  FAIL {f}");
    }
    assert!(failures.is_empty(), "{} package shaders failed", failures.len());
}
