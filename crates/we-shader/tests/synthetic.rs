//! Asset-free tests using an in-memory shader tree, so they run anywhere.

mod common;
use common::*;
use std::collections::HashMap;
use we_shader::*;

const VERT: &str = r#"
#include "common.h"
attribute vec3 a_Position;
attribute vec2 a_TexCoord;
uniform mat4 g_ModelViewProjectionMatrix;
uniform vec3 g_Tint; // {"material":"tint","default":"1 0.5 0"}
uniform float g_Alpha; // {"material":"alpha","default":1.0,"range":[0,1]}
uniform vec2 g_Offsets[3];
varying vec2 v_TexCoord;
varying vec4 v_Extra[2];
void main() {
    gl_Position = mul(g_ModelViewProjectionMatrix, vec4(a_Position, 1.0));
    v_TexCoord = a_TexCoord;
    v_Extra[0] = vec4(g_Tint, g_Alpha);
    v_Extra[1] = vec4(g_Offsets[2], Half(1.0), 0.0);
}
"#;

const FRAG: &str = r#"
// [COMBO] {"material":"tint","combo":"TINT","default":1}
// [COMBO] {"material":"x","combo":"EXTRA","default":2,"require":{"TINT":1}}
#if TINT
#include "tint.h"
#endif
#require LightingV1
uniform sampler2D g_Texture0; // {"material":"albedo","default":"util/white"}
uniform sampler2D g_Texture1; // {"hidden":true,"default":"_rt_FullDepthBuffer","combo":"DEPTH"}
uniform float g_Time;
varying vec4 v_TexCoord;
varying vec4 v_Extra[2];
void main() {
    vec4 c = texSample2D(g_Texture0, v_TexCoord.xy);
#if TINT
    c.rgb = ApplyTint(c.rgb);
#endif
    c.rgb += PerformLighting_V1(vec3(0.0), c.rgb, vec3(0.0, 0.0, 1.0), vec3(0.0), vec3(0.0), vec3(0.0), 0.5, 0.0);
    gl_FragColor = c * v_Extra[0] * frac(g_Time) + pow(c, 2.0) * lerp(0.0, 1.0, saturate(max(0, c.r)));
}
"#;

fn tree(extra: &[(&str, &str)]) -> MapSource {
    let mut m: HashMap<String, Vec<u8>> = HashMap::new();
    m.insert("shaders/t.vert".into(), VERT.into());
    m.insert("shaders/t.frag".into(), FRAG.into());
    // included twice (by vertex shader and indirectly) must be harmless: no guards
    m.insert("shaders/common.h".into(), "float Half(float x) { return x * 0.5; }\n".into());
    m.insert("shaders/tint.h".into(), "#include \"common.h\"\nvec3 ApplyTint(vec3 c) { return c * Half(2.0); }\n".into());
    for (k, v) in extra {
        m.insert(k.to_string(), v.as_bytes().to_vec());
    }
    MapSource(m)
}

#[test]
fn compiles_and_validates() {
    let p = compile_program(&tree(&[]), "t", &no_combos()).unwrap();
    for c in [&p.vertex, &p.fragment] {
        spirv_val(&c.spirv, &format!("synthetic_{:?}", c.stage)).unwrap();
    }
}

#[test]
fn interface_contract() {
    let p = compile_program(&tree(&[]), "t", &no_combos()).unwrap();
    let (v, f) = (&p.vertex, &p.fragment);

    // attributes: fixed table
    let attr = |n: &str| v.attributes.iter().find(|a| a.name == n).unwrap().location;
    assert_eq!((attr("a_Position"), attr("a_TexCoord")), (0, 1));

    // varyings: vertex order, arrays take N slots, same location by name in the fragment stage
    let loc = |c: &Compiled, n: &str| c.varyings.iter().find(|x| x.name == n).map(|x| (x.ty.clone(), x.location));
    assert_eq!(loc(v, "v_TexCoord"), Some(("vec4".into(), 0))); // widened from vec2 to match the fragment
    assert_eq!(loc(v, "v_Extra"), Some(("vec4".into(), 1)));
    assert_eq!(loc(f, "v_TexCoord"), loc(v, "v_TexCoord"));
    assert_eq!(loc(f, "v_Extra"), loc(v, "v_Extra"));
    assert!(v.glsl.contains("v_TexCoord = vec4(a_TexCoord, 0.0, 1.0);"), "{}", v.glsl);

    // samplers: binding 2 + N, annotations carried over
    assert!(f.glsl.contains("layout(set = 0, binding = 2) uniform sampler2D g_Texture0;"));
    let s0 = &f.samplers[0];
    assert_eq!((s0.index, s0.default_texture.as_deref()), (0, Some("util/white")));
    assert_eq!(f.samplers[1].default_texture.as_deref(), Some("_rt_FullDepthBuffer"));
    assert_eq!(f.samplers[1].combo.as_deref(), Some("DEPTH"));

    // UBO: binding 0 (vs) / 1 (fs), std140, annotation data
    assert!(v.glsl.contains("set = 0, binding = 0) uniform VsGlobals"));
    assert!(f.glsl.contains("set = 0, binding = 1) uniform FsGlobals"));
    let u = |n: &str| v.uniforms.iter().find(|u| u.name == n).unwrap();
    assert_eq!((u("g_ModelViewProjectionMatrix").offset, u("g_ModelViewProjectionMatrix").size), (0, 64));
    assert_eq!(u("g_Tint").offset, 64);
    assert_eq!(u("g_Alpha").offset, 76); // packs into vec3's tail
    assert_eq!((u("g_Offsets").offset, u("g_Offsets").array_stride, u("g_Offsets").size), (80, Some(16), 48));
    assert_eq!(v.ubo_size, 128);
    assert_eq!(u("g_Tint").material.as_deref(), Some("tint"));
    assert_eq!(u("g_Tint").default.as_ref().unwrap(), "1 0.5 0");
    assert_eq!(u("g_Alpha").range.as_ref().unwrap().to_string(), "[0,1]");
    assert_eq!(f.uniforms.len(), 1);
    assert_eq!(f.uniforms[0].name, "g_Time");

    // offsets agree with what glslang actually produced
    for (c, block) in [(v, "VsGlobals"), (f, "FsGlobals")] {
        let offs = spirv_member_offsets(&c.spirv, block);
        for u in &c.uniforms {
            assert_eq!(offs[&u.name], u.offset, "{block}.{}", u.name);
        }
    }

    // GL -> Vulkan: fragment output declared, depth remapped in the vertex stage
    assert!(f.glsl.contains("layout(location = 0) out vec4 out_FragColor;"));
    assert!(v.glsl.contains("gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5;"));
}

#[test]
fn combos_defaults_overrides_and_conditional_includes() {
    // defaults: TINT=1 pulls in tint.h
    let p = compile_program(&tree(&[]), "t", &no_combos()).unwrap();
    assert_eq!(p.fragment.combos["TINT"], 1);
    assert_eq!(p.fragment.combos["EXTRA"], 2); // default applies even though `require` is unmet/met
    assert!(p.fragment.glsl.contains("ApplyTint"));
    let decls = &p.fragment.combo_decls;
    assert!(decls.iter().any(|d| d.name == "EXTRA" && !d.require.is_empty()));

    // TINT=0: include (and its use) stays inside the #if. The file need not even exist.
    let mut t = tree(&[]);
    t.0.remove("shaders/tint.h");
    let c = compile(&t, "t", Stage::Fragment, &combos(&[("tint", 0)])).unwrap();
    assert!(!c.glsl.contains("ApplyTint"));
    assert_eq!(c.combos["TINT"], 0);

    // TINT=1 but the file is missing: real error, not a silent comment
    let e = compile(&t, "t", Stage::Fragment, &no_combos()).unwrap_err();
    assert!(e.to_string().contains("tint.h"), "{e}");
}

#[test]
fn include_once_and_require_stub() {
    let p = compile_program(&tree(&[]), "t", &no_combos()).unwrap();
    // common.h is included by tint.h as well as the vertex shader; Half must be defined once per stage
    assert_eq!(p.fragment.glsl.matches("float Half(").count(), 1);
    assert!(p.fragment.glsl.contains("PerformLighting_V1("));
}

#[test]
fn stray_endif_is_tolerated() {
    let t = tree(&[
        ("shaders/s.vert", "attribute vec3 a_Position;\nvoid main() { gl_Position = vec4(a_Position, 1.0); }\n#endif\n"),
        ("shaders/s.frag", "#if 1\nvoid main() { gl_FragColor = vec4(1.0); }\n"),
    ]);
    compile_program(&t, "s", &no_combos()).unwrap();
}

#[test]
fn single_stage_compile_and_missing_files() {
    let t = tree(&[("shaders/only.frag", "void main() { gl_FragColor = vec4(1.0); }\n")]);
    compile(&t, "only", Stage::Fragment, &no_combos()).unwrap();
    assert!(matches!(compile(&t, "only", Stage::Vertex, &no_combos()), Err(Error::NotFound(_))));
    assert!(matches!(compile(&t, "nope", Stage::Fragment, &no_combos()), Err(Error::NotFound(_))));
}

#[test]
fn mix_accepts_a_scalar_where_a_vector_is_expected() {
    // HLSL promotes the scalar; some workshop shaders rely on it (`mix(luma, colour, amount)`)
    let src = "uniform float g_Time;\nvoid main() {\n  vec3 c = vec3(g_Time);\n  float l = g_Time;\n  \
               vec3 a = mix(l, c, 0.5);\n  vec3 b = mix(c, l, 0.5);\n  vec4 d = mix(l, vec4(c, 1.0), g_Time);\n  \
               gl_FragColor = vec4(a + b, 1.0) + d + vec4(mix(c, c, 0.25), mix(1.0, 2.0, 0.5));\n}\n";
    compile(&tree(&[("shaders/m.frag", src)]), "m", Stage::Fragment, &no_combos()).unwrap();
}

#[test]
fn syntax_errors_report_the_final_glsl() {
    let t = tree(&[("shaders/bad.frag", "void main() { gl_FragColor = vec4(1.0) }\n")]);
    match compile(&t, "bad", Stage::Fragment, &no_combos()) {
        Err(Error::Compile { glsl, message, .. }) => {
            assert!(glsl.contains("out_FragColor"));
            assert!(message.contains("error"));
        }
        other => panic!("expected compile error, got {other:?}"),
    }
}

#[test]
fn layered_source_prefers_first_layer() {
    let top = MapSource(HashMap::from([("shaders/x.frag".to_string(), b"void main() { gl_FragColor = vec4(0.0); }".to_vec())]));
    let bottom = MapSource(HashMap::from([("shaders/x.frag".to_string(), b"void main() { gl_FragColor = vec4(1.0); }".to_vec())]));
    let l = LayeredSource::new(vec![Box::new(top), Box::new(bottom)]);
    assert!(compile(&l, "x", Stage::Fragment, &no_combos()).unwrap().glsl.contains("vec4(0.0)"));
}

/// Sprite particles are instanced (the quad corner comes from the vertex index, so `a_TexCoordVec4` keeps only its zw per
/// instance); a shader that declares `a_PositionVec4` (rope) gets all four floats from the vertex buffer instead.
#[test]
fn rope_attributes_are_per_vertex_and_sprite_ones_are_instanced() {
    let vs = |position: &str| {
        let mut m: HashMap<String, Vec<u8>> = HashMap::new();
        let vert = format!(
            "{position}\nattribute vec4 a_TexCoordVec4;\nattribute vec4 a_Color;\nvarying vec4 v_Color;\n\
             void main() {{\n gl_Position = vec4({}, 1.0) + a_TexCoordVec4;\n v_Color = a_Color;\n}}\n",
            if position.contains("Vec4") { "a_PositionVec4.xyz" } else { "a_Position" }
        );
        m.insert("shaders/p.vert".into(), vert.into_bytes());
        m.insert("shaders/p.frag".into(), "varying vec4 v_Color;\nvoid main() {\n gl_FragColor = v_Color;\n}\n".into());
        compile(&MapSource(m), "p", Stage::Vertex, &no_combos()).unwrap()
    };
    let sprite = vs("attribute vec3 a_Position;");
    assert!(sprite.glsl.contains("we_TexCoordZW"), "{}", sprite.glsl);
    let rope = vs("attribute vec4 a_PositionVec4;");
    assert!(!rope.glsl.contains("we_TexCoordZW"), "{}", rope.glsl);
    assert!(rope.glsl.contains("in vec4 a_TexCoordVec4;"), "{}", rope.glsl);
    spirv_val(&rope.spirv, "rope_vertex").unwrap();
}
