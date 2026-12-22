//! Wallpaper Engine shader dialect -> Vulkan SPIR-V.
//!
//! # Pipeline
//! 1. Load `shaders/<name>.vert|frag` and (recursively) every `#include`d file, patching
//!    `#require LightingV1` with the generated stub (same as upstream).
//! 2. Prepend `#version 450`, the HLSL-compat macro header and `#define COMBO value` lines
//!    (user combos + declared defaults) and run a **real** preprocessor pass (shaderc `-E`)
//!    with an include callback. `#include`s therefore stay *inside* their `#if` blocks.
//!    This is the fix for the upstream bug where all includes were hoisted out of their
//!    conditionals (so `SOFTBLEND_DEPTH_SAMPLER` was undeclared in `genericparticle.frag`).
//! 3. Rewrite the preprocessed text into Vulkan GLSL: loose `uniform`s into std140 UBOs,
//!    `attribute`/`varying` into explicit locations, `gl_FragColor` into an output, GL-only
//!    built-ins into Vulkan ones, plus upstream's vec2->vec4 varying compatibility fix-ups.
//! 4. Compile to SPIR-V (Vulkan 1.3 target) with shaderc.
//!
//! # Interface contract (the renderer relies on this)
//! * Descriptor set 0 only.
//!   * binding 0: `VsGlobals` UBO (std140) with the vertex stage's non-sampler uniforms;
//!   * binding 1: `FsGlobals` UBO (std140) with the fragment stage's non-sampler uniforms;
//!     a block is **omitted when the stage has no uniforms** (`ubo_size == 0`);
//!   * binding `2 + N`: `sampler2D g_TextureN` (shared by both stages). Samplers whose name
//!     is not `g_Texture<digit>` (e.g. `g_TextureShadowAtlas`) get indices from 16 upward.
//!     `sampler2DComparison` is `sampler2DShadow`, `sampler2DBackBuffer` is `sampler2D`.
//! * Vertex attribute locations come from a fixed table by name ([`attribute_location`]), so
//!   vertex buffer layouts can be shared between shaders. Unknown names get 32 + order.
//!   `a_TexCoordVec4` is special: only its zw part is an attribute (per instance); xy is the sprite quad
//!   corner derived from `gl_VertexIndex`, so particle sprites are drawn instanced.
//! * Varying locations: the vertex shader's `varying` declarations in order are 0, 1, 2...;
//!   the fragment stage receives the same location *by name*.
//! * Fragment output: `layout(location = 0) out vec4 out_FragColor` (was `gl_FragColor`).
//! * **Clip space / orientation**: shaders keep OpenGL semantics and the renderer must use a
//!   **standard positive-height Vulkan viewport**. With it, clip y = -1 maps to framebuffer
//!   row 0, exactly as in OpenGL, so render-target memory layout, texcoords, `dFdx`/`dFdy`
//!   signs and `gl_FragCoord` are all GL-identical (`ddy(x)` is upstream's `dFdy(-(x))`).
//!   Only final presentation / CPU readback must flip rows to get a top-down image.
//!   The one GL->Vulkan adjustment done in the shader is depth: the vertex stage's `main` is
//!   wrapped so that `gl_Position.z = (z + w) / 2` (GL [-w, w] -> Vulkan [0, w]).
//! * Uniform initializers (`uniform float a = 1.0;`) are dropped; take defaults from the
//!   annotation (`UniformDecl::default`).
//!
//! Combos: missing combos get their declared default **regardless of `require`** (identical to
//! upstream); [`ComboDecl::is_active`] is exposed if callers want stricter semantics.
//! Combos attached to sampler annotations (`"combo":"NORMALMAP"`) are *not* inferred from bound
//! textures here: callers pass them in `combos`.

mod cache;
mod layout;
mod parse;
mod source;
mod truncate;

pub use cache::{compile_program_cached, prune as prune_cache};
pub use parse::{parse_combo_decls, parse_uniform_annotations, ComboDecl};
pub use source::{DirSource, LayeredSource, MapSource, ShaderSource};

use regex::Regex;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Stage {
    Vertex,
    Fragment,
}

impl Stage {
    pub fn extension(self) -> &'static str {
        match self {
            Stage::Vertex => "vert",
            Stage::Fragment => "frag",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("shader source not found: {0}")]
    NotFound(String),
    #[error("{stage:?} shader `{name}` failed to compile: {message}")]
    Compile { name: String, stage: Stage, message: String, glsl: String },
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UniformDecl {
    pub name: String,
    /// GLSL type (`float`, `vec4`, `mat4`, `mat4x3`, `uint`, ...).
    pub ty: String,
    pub array_len: Option<u32>,
    /// Byte offset inside the stage's UBO (std140).
    pub offset: u32,
    /// Total byte size (whole array for arrays).
    pub size: u32,
    /// Array element stride (std140: multiple of 16).
    pub array_stride: Option<u32>,
    /// `"default"` from the annotation. Vectors are usually strings like `"1 0.5 0"`.
    pub default: Option<Value>,
    /// `"material"` key: the name material/scene JSON files use to set this uniform.
    pub material: Option<String>,
    pub range: Option<Value>,
    /// Full annotation object, for anything else (`"combo"`, `"hidden"`, `"order"`, ...).
    pub annotation: Option<Value>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SamplerDecl {
    pub name: String,
    /// `sampler2D`, `sampler2DShadow`, `sampler3D`, ...
    pub ty: String,
    /// `N` of `g_TextureN`; descriptor binding is `2 + index`.
    pub index: u32,
    /// `"default"` annotation, e.g. `"util/white"` or `"_rt_FullFrameBuffer"`.
    pub default_texture: Option<String>,
    pub combo: Option<String>,
    pub format: Option<String>,
    pub annotation: Option<Value>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IoDecl {
    pub name: String,
    pub ty: String,
    pub location: u32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Compiled {
    pub stage: Stage,
    /// Stored next to the metadata by the cache, not inside it.
    #[serde(skip)]
    pub spirv: Vec<u32>,
    pub uniforms: Vec<UniformDecl>,
    /// Size of this stage's UBO in bytes; 0 = no UBO was emitted.
    pub ubo_size: u32,
    pub samplers: Vec<SamplerDecl>,
    /// Vertex stage: vertex inputs. Empty for fragment.
    pub attributes: Vec<IoDecl>,
    /// Vertex stage: outputs. Fragment stage: inputs.
    pub varyings: Vec<IoDecl>,
    /// All combos in effect (upper-case), after defaults were applied.
    pub combos: BTreeMap<String, i32>,
    /// Combo declarations found in the sources (including includes).
    pub combo_decls: Vec<ComboDecl>,
    /// The final Vulkan GLSL that was handed to shaderc (for debugging; empty when loaded from the cache).
    #[serde(skip)]
    pub glsl: String,
}

/// Both stages compiled together (varying types are reconciled across them).
#[derive(Debug, Clone)]
pub struct Program {
    pub vertex: Compiled,
    pub fragment: Compiled,
}

/// Fixed vertex-attribute location table (stable across shaders).
pub fn attribute_location(name: &str) -> Option<u32> {
    const T: &[&str] = &[
        "a_Position",
        "a_TexCoord",
        "a_Normal",
        "a_Color",
        "a_Tangent4",
        "a_BlendIndices",
        "a_BlendWeights",
        "a_PositionVec4",
        "a_TexCoordVec4",
        "a_TexCoordVec4C1",
        "a_TexCoordVec4C2",
        "a_TexCoordVec4C3",
        "a_Color4u",
        "a_PositionC1",
        "a_TexCoordVec3C2",
        "a_PuppetShadowData",
        "a_TexCoordC1",
        "a_TexCoordC2",
        "a_TexCoordC3",
        "a_TexCoordC4",
    ];
    T.iter().position(|n| *n == name).map(|i| i as u32)
}

/// Compile one stage. `name` is the shader path without extension, e.g. `"genericimage4"`
/// or `"effects/blend"`. `combos` keys are matched case-insensitively.
pub fn compile(src: &dyn ShaderSource, name: &str, stage: Stage, combos: &BTreeMap<String, i32>) -> Result<Compiled> {
    let p = prepare(src, name, combos, Some(stage))?;
    finish(&p, stage)
}

/// Compile both stages (the other stage's files must exist).
pub fn compile_program(src: &dyn ShaderSource, name: &str, combos: &BTreeMap<String, i32>) -> Result<Program> {
    let p = prepare(src, name, combos, None)?;
    Ok(Program { vertex: finish(&p, Stage::Vertex)?, fragment: finish(&p, Stage::Fragment)? })
}

/// Macro/compat header, prepended to every stage after `#version`.
fn header() -> &'static str {
    static H: OnceLock<String> = OnceLock::new();
    H.get_or_init(|| {
        // HLSL lets scalars broadcast in pow/min/max in either argument position; GLSL does not.
        let mut o = String::new();
        for (f, vecs) in [("pow", true), ("min", true), ("max", true)] {
            let _ = vecs;
            o.push_str(&format!("float we_{f}(float a, float b) {{ return {f}(a, b); }}\n"));
            for n in 2..=4 {
                let v = format!("vec{n}");
                o.push_str(&format!("{v} we_{f}({v} a, {v} b) {{ return {f}(a, b); }}\n"));
                o.push_str(&format!("{v} we_{f}({v} a, float b) {{ return {f}(a, {v}(b)); }}\n"));
                if f != "pow" {
                    o.push_str(&format!("{v} we_{f}(float a, {v} b) {{ return {f}({v}(a), b); }}\n"));
                }
            }
            if f != "pow" {
                o.push_str(&format!(
                    "int we_{f}(int a, int b) {{ return {f}(a, b); }}\nuint we_{f}(uint a, uint b) {{ return {f}(a, b); }}\n"
                ));
            }
            o.push_str(&format!("#define {f} we_{f}\n"));
        }
        // Same for `mix` with a scalar end point (`mix(luma, colour, amount)`). A user-defined `mix` hides the built-in
        // ones, so this is a complete set of wrappers, switched on by the `#define` below.
        o.push_str("float we_mix(float a, float b, float t) { return mix(a, b, t); }\n");
        for n in 2..=4 {
            let v = format!("vec{n}");
            for (x, y, t) in [(&v[..], &v[..], &v[..]), (&v, &v, "float"), ("float", &v, "float"), (&v, "float", "float")] {
                let (cx, cy) =
                    (if x == "float" { format!("{v}(a)") } else { "a".into() }, if y == "float" { format!("{v}(b)") } else { "b".into() });
                o.push_str(&format!("{v} we_mix({x} a, {y} b, {t} t) {{ return mix({cx}, {cy}, t); }}\n"));
            }
            o.push_str(&format!("{v} we_mix({v} a, {v} b, bvec{n} t) {{ return mix(a, b, t); }}\n"));
        }
        o.push_str("#define mix we_mix\n");
        format!("precision highp float;\n{}{}", BODY, o)
    })
}

const BODY: &str = "\
#define mul(x, y) ((y) * (x))
#define lerp mix
#define frac fract
#define CAST2(x) (vec2(x))
#define CAST3(x) (vec3(x))
#define CAST4(x) (vec4(x))
#define CAST3X3(x) (mat3(x))
#define float2 vec2
#define float3 vec3
#define float4 vec4
#define int2 ivec2
#define int3 ivec3
#define int4 ivec4
#define saturate(x) (clamp(x, 0.0, 1.0))
#define texSample2D texture
#define texSample2DLod textureLod
#define texSample2DCompare(s, uv, r) vec4(texture(s, vec3(uv, r)))
#define sampler2DComparison sampler2DShadow
#define sampler2DBackBuffer sampler2D
#define log10(x) (log2(x) * 0.301029995663981)
#define atan2 atan
#define fmod(x, y) ((x)-(y)*trunc((x)/(y)))
#define ddx dFdx
#define ddy(x) dFdy(-(x))
#define CASTF(x) float(x)
#define CASTI(x) int(x)
#define CASTU(x) uint(x)
#define texLoad2D(s, uv, res) texelFetch(s, ivec2((uv) * (res)), 0)
#define texSample2DBackBuffer(s, uv, res) texture(s, uv)
#define clip(x) if ((x) < 0.0) discard
#define sample we_sample
#define GLSL 1
";

const LIGHTING_V1: &str = "\
// begin of generated module LightingV1
vec3 PerformLighting_V1(vec3 worldPos, vec3 albedo, vec3 normal, vec3 viewDir,
    vec3 specularTint, vec3 baseReflectance, float roughness, float metallic)
{
    return vec3(0.0);
}
// end of generated module LightingV1
";

struct Side {
    main_path: String,
    /// path -> patched text, for main + every reachable include
    files: HashMap<String, String>,
    /// preprocessed (post-`-E`) text with compat fix-ups applied
    pre: String,
}

struct Prepared {
    name: String,
    combos: BTreeMap<String, i32>,
    combo_decls: Vec<ComboDecl>,
    vert: Option<Side>,
    frag: Option<Side>,
    /// vertex varyings in declaration order (after fix-ups): name -> first location
    var_loc: HashMap<String, u32>,
    /// first location after the vertex varyings
    var_end: u32,
}

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}

/// Upstream tolerates unbalanced conditionals ("most likely a syntax error, ignore"); some
/// workshop shaders rely on that. Drop stray `#else/#elif/#endif` and close unterminated `#if`s.
fn balance_conditionals(text: &str) -> String {
    let (mut depth, mut in_block) = (0usize, false);
    let mut out = String::with_capacity(text.len() + 16);
    for line in text.split_inclusive('\n') {
        let t = line.trim_start();
        let mut keep = true;
        if !in_block {
            if let Some(d) = t.strip_prefix('#') {
                let d = d.trim_start();
                let word: String = d.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
                match word.as_str() {
                    "if" | "ifdef" | "ifndef" => depth += 1,
                    "endif" if depth == 0 => keep = false,
                    "endif" => depth -= 1,
                    "else" | "elif" if depth == 0 => keep = false,
                    _ => {}
                }
            }
        }
        // crude block-comment tracking (good enough for directive detection)
        let mut rest = line;
        loop {
            if in_block {
                match rest.find("*/") {
                    Some(i) => {
                        in_block = false;
                        rest = &rest[i + 2..];
                    }
                    None => break,
                }
            } else {
                let (b, l) = (rest.find("/*"), rest.find("//"));
                match (b, l) {
                    (Some(i), Some(j)) if j < i => break,
                    (Some(i), _) => {
                        in_block = true;
                        rest = &rest[i + 2..];
                    }
                    _ => break,
                }
            }
        }
        if keep {
            out.push_str(line);
        } else {
            out.push_str("// (stray directive dropped) ");
            out.push_str(line);
        }
    }
    for _ in 0..depth {
        out.push_str("\n#endif\n");
    }
    out
}

fn patch_requires(text: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"(?m)^[ \t]*#require[ \t]+(\w+)[ \t]*\r?$")
        .replace_all(text, |c: &regex::Captures| match &c[1] {
            "LightingV1" => LIGHTING_V1.to_string(),
            other => format!("// unknown #require module {other}\n"),
        })
        .into_owned()
}

/// `vec2 x = <scalar>;` (HLSL implicit splat) -> `vec2 x = vec2(<scalar>);`. A vector constructor
/// accepts a scalar, the same vector or a longer vector, so wrapping every single-declarator
/// initializer is always valid.
fn wrap_vector_initializers(text: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = re(&R, r"(?m)\b((?:vec|float)[234])(\s+\w+\s*=\s*)([^;{}\n]+);");
    r.replace_all(text, |c: &regex::Captures| {
        let rhs = c[3].trim();
        // skip multi-declarator lines (a top-level comma) and already-wrapped constructors
        let mut depth = 0i32;
        let mut top_comma = false;
        for ch in rhs.chars() {
            match ch {
                '(' | '[' => depth += 1,
                ')' | ']' => depth -= 1,
                ',' if depth == 0 => top_comma = true,
                _ => {}
            }
        }
        if top_comma || depth != 0 {
            return c[0].to_string();
        }
        format!("{}{}{}({});", &c[1], &c[2], &c[1], rhs)
    })
    .into_owned()
}

/// Rewrites of constructs that are invalid GLSL but that NVIDIA's GL compiler (which upstream
/// runs on) accepts and some workshop shaders rely on:
/// * `float x = texSample2D(..);` -> takes the first component
/// * `(a < b) * x` -> bool operand of an arithmetic `*` is converted to float
/// * `float x = int(..)` used as an int -> declared int
/// * `int x = step(..)` -> declared float (HLSL converts the float to int implicitly; the value is 0 or 1 either way)
/// * `uint x = float % int` -> operands converted to uint
/// * `COMBO ? a : b` -> integer macro used as a ternary condition
fn lenient_fixups(text: &str) -> String {
    static M: OnceLock<Regex> = OnceLock::new();
    let text = &*re(&M, r"(?m)\buint(\s+\w+\s*=\s*)([\w.]+)\s*%\s*(\w+)\s*;").replace_all(text, "uint${1}uint(${2}) % uint(${3});");
    let text = &*wrap_vector_initializers(text);
    static D: OnceLock<Regex> = OnceLock::new();
    let text = &*re(&D, r"(?m)\bfloat(\s+\w+\s*=\s*int\()").replace_all(text, "int${1}");
    static S: OnceLock<Regex> = OnceLock::new();
    let text = &*re(&S, r"(?m)\bint(\s+\w+\s*=\s*step\()").replace_all(text, "float${1}");
    static C: OnceLock<Regex> = OnceLock::new();
    let text = &*re(&C, r"(?m)(=\s*)([A-Z][A-Z0-9_]{2,})(\s*\?)").replace_all(text, "${1}bool(${2})${3}");
    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let a = re(&A, r"(?m)\bfloat\s+(\w+)\s*=\s*(texSample2D\([^;]*\))\s*;");
    let t = a.replace_all(text, "float ${1} = (${2}).x;");
    let b = re(&B, r"\(([^()\n]*?(?:<=|>=|==|!=|<|>)[^()\n]*?)\)(\s*\*\s*[0-9.]+)");
    b.replace_all(&t, "float(${1})${2}").into_owned()
}

fn candidates(requester: &str, requested: &str) -> Vec<String> {
    let mut v = vec![];
    if let Some((dir, _)) = requester.rsplit_once('/') {
        v.push(normalize(&format!("{dir}/{requested}")));
    }
    v.push(normalize(&format!("shaders/{requested}")));
    v.push(normalize(requested));
    v
}

fn normalize(p: &str) -> String {
    let mut out: Vec<&str> = vec![];
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out.join("/")
}

/// Load `path` and every include reachable from it (a superset: includes in dead `#if` branches
/// are loaded too, missing ones are skipped silently).
fn collect(src: &dyn ShaderSource, path: &str, files: &mut HashMap<String, String>) -> Result<()> {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = re(&R, r#"(?m)^[ \t]*#[ \t]*include[ \t]+"([^"]+)""#);
    let bytes = src.read(path).ok_or_else(|| Error::NotFound(path.to_string()))?;
    let text = balance_conditionals(&patch_requires(&lenient_fixups(&String::from_utf8_lossy(&bytes))));
    let incs: Vec<String> = r.captures_iter(&text).map(|c| c[1].to_string()).collect();
    files.insert(path.to_string(), text);
    for inc in incs {
        if let Some(found) = candidates(path, &inc).into_iter().find(|c| files.contains_key(c) || src.read(c).is_some()) {
            if !files.contains_key(&found) {
                collect(src, &found, files)?;
            }
        }
    }
    Ok(())
}

/// `(texture slot, combo name)` for every `uniform sampler2D g_TextureN; // {"combo":"X",..}`
/// annotation in either stage (and their includes), including ones inside inactive `#if`
/// branches -- exactly what is needed to switch such combos on when a texture is bound to the
/// slot, as upstream does.
pub fn sampler_combos(src: &dyn ShaderSource, name: &str) -> Vec<(u32, String)> {
    let mut out: Vec<(u32, String)> = vec![];
    for stage in [Stage::Vertex, Stage::Fragment] {
        let mut files = HashMap::new();
        if collect(src, &format!("shaders/{name}.{}", stage.extension()), &mut files).is_err() {
            continue;
        }
        let mut notes = BTreeMap::new();
        for text in files.values() {
            parse::parse_uniform_annotations(text, &mut notes);
        }
        for (n, v) in notes {
            let Some(idx) = n.strip_prefix("g_Texture").and_then(|d| d.parse::<u32>().ok()) else { continue };
            if let Some(c) = v.get("combo").and_then(|c| c.as_str()) {
                let e = (idx, c.to_ascii_uppercase());
                if !out.contains(&e) {
                    out.push(e);
                }
            }
        }
    }
    out
}

fn prepare(src: &dyn ShaderSource, name: &str, user: &BTreeMap<String, i32>, only: Option<Stage>) -> Result<Prepared> {
    let load = |stage: Stage, required: bool| -> Result<Option<(String, HashMap<String, String>)>> {
        let path = format!("shaders/{name}.{}", stage.extension());
        let mut files = HashMap::new();
        match collect(src, &path, &mut files) {
            Ok(()) => Ok(Some((path, files))),
            Err(Error::NotFound(_)) if !required => Ok(None),
            Err(e) => Err(e),
        }
    };
    let v = load(Stage::Vertex, only != Some(Stage::Fragment))?;
    let f = load(Stage::Fragment, only != Some(Stage::Vertex))?;

    // combos: caller's, then declared defaults for the rest (decls from both stages)
    let mut decls: Vec<ComboDecl> = vec![];
    for (_, files) in v.iter().chain(f.iter()) {
        let mut keys: Vec<_> = files.keys().collect();
        keys.sort();
        for k in keys {
            for d in parse_combo_decls(&files[k]) {
                if !decls.iter().any(|x| x.name == d.name) {
                    decls.push(d);
                }
            }
        }
    }
    let mut combos: BTreeMap<String, i32> = user.iter().map(|(k, v)| (k.to_ascii_uppercase(), *v)).collect();
    for d in &decls {
        if let (false, Some(def)) = (combos.contains_key(&d.name), d.default) {
            combos.insert(d.name.clone(), def);
        }
    }

    let build = |x: Option<(String, HashMap<String, String>)>| -> Result<Option<Side>> {
        let Some((main_path, files)) = x else { return Ok(None) };
        let pre = preprocess(&main_path, &files, &combos)?;
        if std::env::var_os("WE_DUMP_GLSL").is_some_and(|v| v.to_string_lossy() == name) {
            eprintln!("==== {main_path} combos {combos:?}\n{pre}");
        }
        Ok(Some(Side { main_path, files, pre }))
    };
    let mut vert = build(v)?;
    let mut frag = build(f)?;

    if let (Some(v), Some(f)) = (vert.as_mut(), frag.as_mut()) {
        apply_varying_compat(v, f);
    }

    // A fragment shader may read a varying the vertex shader never declares (OpenGL tolerates it
    // and the value is undefined). Declare it, unwritten, in the vertex stage so the interfaces
    // match under Vulkan.
    if let (Some(v), Some(f)) = (vert.as_mut(), frag.as_ref()) {
        let have: std::collections::HashSet<String> =
            scan_decls(&v.pre, "varying").into_iter().flat_map(|d| d.vars.into_iter().map(|(n, _)| n)).collect();
        let mut extra = String::new();
        for d in scan_decls(&f.pre, "varying") {
            for (n, arr) in d.vars {
                if !have.contains(&n) {
                    let suffix = arr.map(|a| format!("[{a}]")).unwrap_or_default();
                    extra.push_str(&format!("\nvarying {} {n}{suffix};", d.ty));
                }
            }
        }
        v.pre.push_str(&extra);
    }

    let mut var_loc = HashMap::new();
    let mut var_end = 0u32;
    if let Some(v) = &vert {
        for d in scan_decls(&v.pre, "varying") {
            for (n, arr) in d.vars {
                var_loc.entry(n).or_insert(var_end);
                var_end += slots(&d.ty, arr);
            }
        }
    }
    Ok(Prepared { name: name.to_string(), combos, combo_decls: decls, vert, frag, var_loc, var_end })
}

/// Run shaderc's preprocessor over `#version + header + combos + main file`.
fn preprocess(main_path: &str, files: &HashMap<String, String>, combos: &BTreeMap<String, i32>) -> Result<String> {
    let mut text = String::from("#version 450\n");
    text.push_str(header());
    for (k, v) in combos {
        text.push_str(&format!("#define {k} {v}\n"));
    }
    // keep original line numbers meaningful in diagnostics
    text.push_str(&format!("#line 1 \"{main_path}\"\n"));
    text.push_str(&files[main_path]);

    let compiler = shaderc::Compiler::new().map_err(|e| Error::Other(e.to_string()))?;
    let mut opts = shaderc::CompileOptions::new().map_err(|e| Error::Other(e.to_string()))?;
    opts.set_source_language(shaderc::SourceLanguage::GLSL);
    opts.set_target_env(shaderc::TargetEnv::Vulkan, shaderc::EnvVersion::Vulkan1_3 as u32);
    let owned: Rc<HashMap<String, String>> = Rc::new(files.clone());
    // WE headers have no include guards and are meant to be included at most once.
    let seen: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    opts.set_include_callback(move |requested, _ty, requester, _depth| {
        for c in candidates(requester, requested) {
            if let Some(content) = owned.get(&c) {
                let first = seen.borrow_mut().insert(c.clone());
                let content = if first { content.clone() } else { String::new() };
                return Ok(shaderc::ResolvedInclude { resolved_name: c, content });
            }
        }
        Err(format!("cannot find include \"{requested}\" (from {requester})"))
    });
    let art =
        compiler.preprocess(&text, main_path, "main", Some(&opts)).map_err(|e| Error::Other(format!("preprocess {main_path}: {e}")))?;
    Ok(art.as_text())
}

/// Interface locations a varying/attribute of this type occupies.
fn slots(ty: &str, arr: Option<u32>) -> u32 {
    let one = match ty.strip_prefix("mat") {
        Some(t) => t.split('x').next().and_then(|c| c.parse().ok()).unwrap_or(1),
        None => 1,
    };
    one * arr.unwrap_or(1)
}

#[derive(Debug)]
struct Decl {
    line: usize,
    quals: Vec<String>,
    ty: String,
    vars: Vec<(String, Option<u32>)>,
}

const QUALS: &[&str] = &["highp", "mediump", "lowp", "flat", "smooth", "noperspective", "centroid", "const"];

/// Find top-level `kw [quals] type name[, name2][N];` declarations (one statement per line).
fn scan_decls(text: &str, kw: &str) -> Vec<Decl> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix(kw) else { continue };
        if !rest.starts_with(char::is_whitespace) || !t.ends_with(';') {
            continue;
        }
        let body = rest.trim_start().trim_end_matches(';');
        // drop initializers (single declarator only)
        let body = body.split('=').next().unwrap().trim();
        let mut words = body.split_whitespace().peekable();
        let mut quals = vec![];
        while let Some(w) = words.peek() {
            if QUALS.contains(w) {
                quals.push(words.next().unwrap().to_string());
            } else {
                break;
            }
        }
        let Some(ty) = words.next() else { continue };
        let rest: String = words.collect::<Vec<_>>().join(" ");
        let mut vars = vec![];
        let mut ok = !rest.is_empty();
        for d in rest.split(',') {
            let d = d.trim();
            let (n, arr) = match d.split_once('[') {
                Some((n, a)) => (n.trim(), a.trim_end_matches(']').trim().parse::<u32>().ok()),
                None => (d, None),
            };
            if n.is_empty() || !n.chars().all(|c| c.is_alphanumeric() || c == '_') || (d.contains('[') && arr.is_none()) {
                ok = false;
                break;
            }
            vars.push((n.to_string(), arr));
        }
        if ok {
            out.push(Decl { line: i, quals, ty: ty.to_string(), vars });
        }
    }
    out
}

/// Upstream's `applyLinkedVaryingCompatibility` + `applyFragmentTexCoordCompatibility`.
fn apply_varying_compat(v: &mut Side, f: &mut Side) {
    static FV4: OnceLock<Regex> = OnceLock::new();
    let fv4 = re(&FV4, r"\bvarying\s+vec4\s+([A-Za-z_][A-Za-z0-9_]*)\s*;");
    let frag_vec4: Vec<String> = fv4.captures_iter(&f.pre).map(|c| c[1].to_string()).collect();
    for n in frag_vec4 {
        let decl = Regex::new(&format!(r"\bvarying\s+vec2\s+{}\s*;", regex::escape(&n))).unwrap();
        if !decl.is_match(&v.pre) {
            continue;
        }
        v.pre = decl.replace_all(&v.pre, format!("varying vec4 {n};").as_str()).into_owned();
        let asg = Regex::new(&format!(r"(?m)(^|\n)([ \t]*){}\s*=\s*([^;\n]+);", regex::escape(&n))).unwrap();
        v.pre = asg.replace_all(&v.pre, |c: &regex::Captures| format!("{}{}{n} = vec4({}, 0.0, 1.0);", &c[1], &c[2], &c[3])).into_owned();
    }

    static WIDE: OnceLock<Regex> = OnceLock::new();
    static A: OnceLock<Regex> = OnceLock::new();
    static B: OnceLock<Regex> = OnceLock::new();
    let wide = re(&WIDE, r"\bvarying\s+vec[34]\s+v_TexCoord\s*;");
    let a = re(&A, r"\bv_TexCoord\b(\s*[-+*/]\s*vec2\s*\()");
    let b = re(&B, r"(vec2\s*\([^)]+\)\s*[-+*/]\s*)\bv_TexCoord\b");
    if wide.is_match(&f.pre) && (a.is_match(&f.pre) || b.is_match(&f.pre)) {
        let s = a.replace_all(&f.pre, "v_TexCoord.xy$1").into_owned();
        f.pre = b.replace_all(&s, "${1}v_TexCoord.xy").into_owned();
    }
}

/// The declarations of one stage, taken out of its source: `lines` is the source with them blanked, the rest is what
/// the generated GLSL declares in their place.
struct Hoisted {
    lines: Vec<String>,
    /// samplers / attributes / varyings are hoisted above the body: upstream's include handling let included code use
    /// declarations that appear later in the including file.
    prologue: Vec<String>,
    extensions: Vec<String>,
    /// (name, type, array length) in declaration order.
    uniforms: Vec<(String, String, Option<u32>)>,
    samplers: Vec<SamplerDecl>,
    attributes: Vec<IoDecl>,
    varyings: Vec<IoDecl>,
}

/// Replace the `uniform` / `attribute` / `varying` declarations of the preprocessed source by Vulkan ones (explicit
/// bindings and locations) and collect what they declared.
fn hoist_declarations(p: &Prepared, side: &Side, stage: Stage, annots: &BTreeMap<String, Value>) -> Hoisted {
    // varying locations (vertex declaration order); unmatched fragment inputs go after
    let mut var_loc = p.var_loc.clone();
    let mut next_extra = p.var_end;

    let mut uniforms: Vec<(String, String, Option<u32>)> = vec![];
    let mut samplers: Vec<SamplerDecl> = vec![];
    let mut attributes: Vec<IoDecl> = vec![];
    let mut varyings: Vec<IoDecl> = vec![];
    let mut extensions: Vec<String> = vec![];
    let mut next_attr = 32u32;
    let mut next_sampler = 16u32;

    let mut lines: Vec<String> = Vec::new();
    let mut prologue: Vec<String> = Vec::new();
    let kinds: [&str; 3] = ["uniform", "attribute", "varying"];
    let mut decl_at: HashMap<usize, (&str, Decl)> = HashMap::new();
    for k in kinds {
        for d in scan_decls(&side.pre, k) {
            decl_at.insert(d.line, (k, d));
        }
    }

    // rope particles are drawn from one full vertex record per corner (`a_PositionVec4` marks them), not instanced
    let per_vertex_particle = decl_at.values().any(|(k, d)| *k == "attribute" && d.vars.iter().any(|(n, _)| n == "a_PositionVec4"));

    static INSTANCE_DECL: OnceLock<Regex> = OnceLock::new();
    let inst_decl = re(&INSTANCE_DECL, r"^\s*in\s+uint\s+gl_(InstanceID|VertexID)\s*;\s*$");

    for (i, line) in side.pre.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("#version") || t.starts_with("#line") {
            lines.push(String::new());
            continue;
        }
        if t.starts_with("#extension") {
            extensions.push(line.to_string());
            lines.push(String::new());
            continue;
        }
        if inst_decl.is_match(line) {
            lines.push(String::new());
            continue;
        }
        let Some((kind, d)) = decl_at.get(&i) else {
            lines.push(line.to_string());
            continue;
        };
        lines.push(String::new());
        match *kind {
            "uniform" => {
                if d.ty.starts_with("sampler") {
                    for (n, _) in &d.vars {
                        let index = n
                            .strip_prefix("g_Texture")
                            .and_then(|r| r.chars().next())
                            .and_then(|c| c.to_digit(10))
                            .filter(|_| n.len() == "g_Texture".len() + 1)
                            .unwrap_or_else(|| {
                                next_sampler += 1;
                                next_sampler - 1
                            });
                        let an = annots.get(n);
                        let s = |k: &str| an.and_then(|a| a.get(k)).and_then(Value::as_str).map(str::to_owned);
                        samplers.push(SamplerDecl {
                            name: n.clone(),
                            ty: d.ty.clone(),
                            index,
                            default_texture: s("default"),
                            combo: s("combo"),
                            format: s("format"),
                            annotation: an.cloned(),
                        });
                        prologue.push(format!("layout(set = 0, binding = {}) uniform {} {};", 2 + index, d.ty, n));
                    }
                } else {
                    for (n, a) in &d.vars {
                        if !uniforms.iter().any(|(x, _, _)| x == n) {
                            uniforms.push((n.clone(), d.ty.clone(), *a));
                        }
                    }
                }
            }
            "attribute" => {
                for (n, _) in &d.vars {
                    let location = attribute_location(n).unwrap_or_else(|| {
                        next_attr += 1;
                        next_attr - 1
                    });
                    attributes.push(IoDecl { name: n.clone(), ty: d.ty.clone(), location });
                    if n == "a_TexCoordVec4" && d.ty == "vec4" && !per_vertex_particle {
                        // particle sprites are instanced: the quad corner (xy) comes from the vertex index, only
                        // zw is per-instance data, so the host writes one record per particle instead of four
                        prologue.push(format!("layout(location = {location}) in vec2 we_TexCoordZW;"));
                        prologue.push(
                            "const vec2 we_corners[4] = vec2[4](vec2(0.0, 1.0), vec2(1.0, 1.0), vec2(1.0, 0.0), vec2(0.0, 0.0));".into(),
                        );
                        prologue.push("#define a_TexCoordVec4 vec4(we_corners[gl_VertexIndex & 3], we_TexCoordZW)".into());
                    } else {
                        prologue.push(format!("layout(location = {location}) in {} {n};", d.ty));
                    }
                }
            }
            _ => {
                for (n, arr) in &d.vars {
                    let location = *var_loc.entry(n.clone()).or_insert_with(|| {
                        next_extra += slots(&d.ty, *arr);
                        next_extra - slots(&d.ty, *arr)
                    });
                    varyings.push(IoDecl { name: n.clone(), ty: d.ty.clone(), location });
                    let flat =
                        if d.ty.starts_with('i') || d.ty.starts_with('u') || d.quals.iter().any(|q| q == "flat") { "flat " } else { "" };
                    let dir = if stage == Stage::Vertex { "out" } else { "in" };
                    let suffix = arr.map(|a| format!("[{a}]")).unwrap_or_default();
                    prologue.push(format!("layout(location = {location}) {flat}{dir} {} {n}{suffix};", d.ty));
                }
            }
        }
    }

    Hoisted { lines, prologue, extensions, uniforms, samplers, attributes, varyings }
}

fn finish(p: &Prepared, stage: Stage) -> Result<Compiled> {
    let side = match stage {
        Stage::Vertex => p.vert.as_ref(),
        Stage::Fragment => p.frag.as_ref(),
    }
    .ok_or_else(|| Error::NotFound(format!("shaders/{}.{}", p.name, stage.extension())))?;

    // annotations come from the raw text of this stage's files
    let mut annots = BTreeMap::new();
    let mut paths: Vec<_> = side.files.keys().collect();
    paths.sort();
    for k in paths {
        parse_uniform_annotations(&side.files[k], &mut annots);
    }

    let Hoisted { lines, prologue, extensions, uniforms, samplers, attributes, varyings } = hoist_declarations(p, side, stage, &annots);

    let members: Vec<(&str, Option<u32>)> = uniforms.iter().map(|(_, t, a)| (t.as_str(), *a)).collect();
    let (placed, ubo_size) =
        layout::pack(&members).ok_or_else(|| Error::Other(format!("shader {}: unsupported uniform type in {:?}", p.name, uniforms)))?;
    let mut udecls = vec![];
    for ((n, t, a), pl) in uniforms.iter().zip(&placed) {
        let an = annots.get(n);
        udecls.push(UniformDecl {
            name: n.clone(),
            ty: t.clone(),
            array_len: *a,
            offset: pl.offset,
            size: pl.size,
            array_stride: pl.stride,
            default: an.and_then(|a| a.get("default")).cloned(),
            material: an.and_then(|a| a.get("material")).and_then(Value::as_str).map(str::to_owned),
            range: an.and_then(|a| a.get("range")).cloned(),
            annotation: an.cloned(),
        });
    }

    let mut out = String::from("#version 450\n");
    for e in &extensions {
        out.push_str(e);
        out.push('\n');
    }
    if !uniforms.is_empty() {
        let (block, binding) = match stage {
            Stage::Vertex => ("VsGlobals", 0),
            Stage::Fragment => ("FsGlobals", 1),
        };
        out.push_str(&format!("layout(std140, set = 0, binding = {binding}) uniform {block} {{\n"));
        for (n, t, a) in &uniforms {
            match a {
                Some(n_el) => out.push_str(&format!("    {t} {n}[{n_el}];\n")),
                None => out.push_str(&format!("    {t} {n};\n")),
            }
        }
        out.push_str("};\n");
    }
    if stage == Stage::Fragment {
        out.push_str("layout(location = 0) out vec4 out_FragColor;\n");
    }
    for l in &prologue {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(&to_vulkan_body(&lines, stage, &p.name)?);
    out.push('\n');

    let spirv = compile_leniently(&mut out, stage, &p.name, side)?;
    Ok(Compiled {
        stage,
        spirv,
        uniforms: udecls,
        ubo_size: if uniforms.is_empty() { 0 } else { ubo_size },
        samplers,
        attributes,
        varyings,
        combos: p.combos.clone(),
        combo_decls: p.combo_decls.clone(),
        glsl: out,
    })
}

/// Map the GL names the shaders use onto their Vulkan counterparts, and wrap a vertex shader's `main` so that depth
/// ends up in Vulkan's 0..1 range.
fn to_vulkan_body(lines: &[String], stage: Stage, name: &str) -> Result<String> {
    let mut body = lines.join("\n");

    static FC: OnceLock<Regex> = OnceLock::new();
    static II: OnceLock<Regex> = OnceLock::new();
    static VI: OnceLock<Regex> = OnceLock::new();
    body = re(&FC, r"\bgl_FragColor\b").replace_all(&body, "out_FragColor").into_owned();
    body = re(&II, r"\bgl_InstanceID\b").replace_all(&body, "gl_InstanceIndex").into_owned();
    body = re(&VI, r"\bgl_VertexID\b").replace_all(&body, "gl_VertexIndex").into_owned();
    if stage == Stage::Vertex {
        static MAIN: OnceLock<Regex> = OnceLock::new();
        let m = re(&MAIN, r"\bvoid\s+main\s*\(\s*(?:void)?\s*\)");
        if !m.is_match(&body) {
            return Err(Error::Other(format!("shader {}: no main() in vertex stage", name)));
        }
        body = m.replace(&body, "void we_main()").into_owned();
        body.push_str("\nvoid main() {\n    we_main();\n    gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5;\n}\n");
    }
    Ok(body)
}

/// Compile, and while the failure is an argument HLSL would have truncated, write the swizzle and try again. `glsl`
/// ends up as what was compiled; a shader that still fails reports its original error.
fn compile_leniently(glsl: &mut String, stage: Stage, name: &str, side: &Side) -> Result<Vec<u32>> {
    /// Each retry mends one line.
    const MAX_RETRIES: usize = 16;
    let original_error = match compile_glsl(glsl, stage, name, side) {
        Ok(spirv) => return Ok(spirv),
        Err(e) => e,
    };
    let mut message = original_error.to_string();
    for _ in 0..MAX_RETRIES {
        let Some(fixed) = truncate::truncate_arguments(glsl, &message) else { break };
        *glsl = fixed;
        match compile_glsl(glsl, stage, name, side) {
            Ok(spirv) => return Ok(spirv),
            Err(e) => message = e.to_string(),
        }
    }
    Err(original_error)
}

fn compile_glsl(glsl: &str, stage: Stage, name: &str, side: &Side) -> Result<Vec<u32>> {
    let compiler = shaderc::Compiler::new().map_err(|e| Error::Other(e.to_string()))?;
    let mut opts = shaderc::CompileOptions::new().map_err(|e| Error::Other(e.to_string()))?;
    opts.set_source_language(shaderc::SourceLanguage::GLSL);
    opts.set_target_env(shaderc::TargetEnv::Vulkan, shaderc::EnvVersion::Vulkan1_3 as u32);
    opts.set_optimization_level(shaderc::OptimizationLevel::Zero);
    let kind = match stage {
        Stage::Vertex => shaderc::ShaderKind::Vertex,
        Stage::Fragment => shaderc::ShaderKind::Fragment,
    };
    match compiler.compile_into_spirv(glsl, kind, &side.main_path, "main", Some(&opts)) {
        Ok(a) => Ok(a.as_binary().to_vec()),
        Err(e) => Err(Error::Compile { name: name.to_string(), stage, message: e.to_string(), glsl: glsl.to_string() }),
    }
}

#[cfg(test)]
mod tests {
    use super::lenient_fixups;

    #[test]
    fn an_int_initialised_from_step_becomes_a_float() {
        let out = lenient_fixups("int bar = step(1 - y, h);\nbar *= step(d, 1 - s);\nint n = 3;");
        assert!(out.starts_with("float bar = step(1 - y, h);"), "{out}");
        assert!(out.contains("int n = 3;"), "{out}");
    }
}
