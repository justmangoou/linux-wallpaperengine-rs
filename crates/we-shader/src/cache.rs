//! On-disk cache of compiled programs. Compiling a scene's shaders (preprocess, rewrite, shaderc) takes seconds; a
//! cached program is one file read.
//!
//! An entry is valid while (a) it was written by the same compiler code (the sources of this crate are hashed into the
//! key, so editing the front-end invalidates everything), and (b) every shader file the compilation read still has the
//! same content: the entry records those files and their hashes, so editing a workshop shader or an `#include` is
//! noticed. Writes are atomic (temp file, rename); a corrupt or foreign file is just a miss.

use crate::{compile_program, Compiled, Program, Result, ShaderSource};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"WESHDR01";
/// The cache directory stops growing past this; the oldest entries go first.
const MAX_BYTES: u64 = 256 << 20;

/// Hash of everything that decides what the compiler produces.
fn compiler_id() -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    for part in
        [include_str!("lib.rs"), include_str!("parse.rs"), include_str!("layout.rs"), include_str!("source.rs"), include_str!("cache.rs")]
    {
        part.hash(&mut h);
    }
    shaderc::get_spirv_version().hash(&mut h);
    h.finish()
}

fn hash_bytes(b: &[u8]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

/// Remembers every file read through it (and what was read, as a hash; `None` = not found).
struct Recording<'a> {
    inner: &'a dyn ShaderSource,
    reads: RefCell<BTreeMap<String, Option<u64>>>,
}

impl ShaderSource for Recording<'_> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let data = self.inner.read(path);
        self.reads.borrow_mut().insert(path.to_string(), data.as_deref().map(hash_bytes));
        data
    }
}

#[derive(Serialize, Deserialize)]
struct Meta {
    deps: BTreeMap<String, Option<u64>>,
    vertex: Compiled,
    fragment: Compiled,
    vertex_words: usize,
    fragment_words: usize,
}

fn entry_path(dir: &Path, name: &str, combos: &BTreeMap<String, i32>) -> PathBuf {
    let mut h = std::hash::DefaultHasher::new();
    (compiler_id(), name, combos).hash(&mut h);
    dir.join(format!("{:016x}.bin", h.finish()))
}

fn load(path: &Path, src: &dyn ShaderSource) -> Option<Program> {
    let bytes = std::fs::read(path).ok()?;
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    let (len, rest) = rest.split_first_chunk::<8>()?;
    let (meta, words) = rest.split_at_checked(u64::from_le_bytes(*len) as usize)?;
    let mut meta: Meta = serde_json::from_slice(meta).ok()?;
    if meta.deps.iter().any(|(p, h)| src.read(p).as_deref().map(hash_bytes) != *h) {
        return None;
    }
    if words.len() != (meta.vertex_words + meta.fragment_words) * 4 {
        return None;
    }
    let (v, f) = words.split_at(meta.vertex_words * 4);
    let to_words = |b: &[u8]| b.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect::<Vec<u32>>();
    meta.vertex.spirv = to_words(v);
    meta.fragment.spirv = to_words(f);
    Some(Program { vertex: meta.vertex, fragment: meta.fragment })
}

fn store(path: &Path, deps: BTreeMap<String, Option<u64>>, p: &Program) -> std::io::Result<()> {
    let meta = serde_json::to_vec(&Meta {
        deps,
        vertex: p.vertex.clone(),
        fragment: p.fragment.clone(),
        vertex_words: p.vertex.spirv.len(),
        fragment_words: p.fragment.spirv.len(),
    })?;
    let mut out = Vec::with_capacity(16 + meta.len() + (p.vertex.spirv.len() + p.fragment.spirv.len()) * 4);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(meta.len() as u64).to_le_bytes());
    out.extend_from_slice(&meta);
    for w in p.vertex.spirv.iter().chain(&p.fragment.spirv) {
        out.extend_from_slice(&w.to_le_bytes());
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, &out)?;
    std::fs::rename(&tmp, path)
}

/// Delete the oldest entries until the directory is under the size cap.
pub fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .filter_map(|e| {
            let e = e.ok()?;
            let m = e.metadata().ok()?;
            m.is_file().then(|| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MAX_BYTES {
        return;
    }
    files.sort();
    for (_, len, path) in files {
        if total <= MAX_BYTES * 3 / 4 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

/// [`compile_program`] through the cache in `dir` (`None`: no cache). A failed compile is never cached.
pub fn compile_program_cached(src: &dyn ShaderSource, name: &str, combos: &BTreeMap<String, i32>, dir: Option<&Path>) -> Result<Program> {
    // dumping the generated GLSL needs a real compile
    let Some(dir) = dir.filter(|_| std::env::var_os("WE_DUMP_GLSL").is_none()) else {
        return compile_program(src, name, combos);
    };
    let path = entry_path(dir, name, combos);
    if let Some(p) = load(&path, src) {
        return Ok(p);
    }
    let rec = Recording { inner: src, reads: RefCell::new(BTreeMap::new()) };
    let program = compile_program(&rec, name, combos)?;
    if let Err(e) = store(&path, rec.reads.into_inner(), &program) {
        log::debug!("shader cache: cannot write {}: {e}", path.display());
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MapSource;
    use std::collections::HashMap;

    fn source(frag_tail: &str) -> MapSource {
        let vert =
            "attribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nuniform mat4 g_ModelViewProjectionMatrix;\nvarying vec2 v_TexCoord;\n\
                    void main() {\n gl_Position = mul(g_ModelViewProjectionMatrix, vec4(a_Position, 1.0));\n v_TexCoord = a_TexCoord;\n}\n";
        let frag = format!(
            "#include \"common.h\"\nuniform sampler2D g_Texture0;\nvarying vec2 v_TexCoord;\n\
             void main() {{\n gl_FragColor = texSample2D(g_Texture0, v_TexCoord) {frag_tail};\n}}\n"
        );
        MapSource(HashMap::from([
            ("shaders/t.vert".to_string(), vert.as_bytes().to_vec()),
            ("shaders/t.frag".to_string(), frag.into_bytes()),
            ("shaders/common.h".to_string(), b"// nothing\n".to_vec()),
        ]))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("we-shader-cache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn second_compile_comes_from_disk_and_equals_the_first() {
        let dir = temp_dir("hit");
        let src = source("* 0.5");
        let c = BTreeMap::new();
        let a = compile_program_cached(&src, "t", &c, Some(&dir)).unwrap();
        assert!(!a.vertex.glsl.is_empty(), "fresh compile keeps the GLSL");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let b = compile_program_cached(&src, "t", &c, Some(&dir)).unwrap();
        assert!(b.vertex.glsl.is_empty(), "served from the cache");
        assert_eq!((&a.vertex.spirv, &a.fragment.spirv), (&b.vertex.spirv, &b.fragment.spirv));
        assert_eq!(format!("{:?}", a.fragment.uniforms), format!("{:?}", b.fragment.uniforms));
        assert_eq!(format!("{:?}", a.fragment.samplers), format!("{:?}", b.fragment.samplers));
        assert_eq!(a.vertex.attributes.len(), b.vertex.attributes.len());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changed_sources_and_combos_miss() {
        let dir = temp_dir("miss");
        let c = BTreeMap::new();
        let a = compile_program_cached(&source("* 0.5"), "t", &c, Some(&dir)).unwrap();
        // the shader text changed: recompiled, different code
        let b = compile_program_cached(&source("* 0.25"), "t", &c, Some(&dir)).unwrap();
        assert!(!b.fragment.glsl.is_empty());
        assert_ne!(a.fragment.spirv, b.fragment.spirv);
        // an included file changed
        let mut inc = source("* 0.5");
        inc.0.insert("shaders/common.h".into(), b"// changed\n#define X 1\n".to_vec());
        assert!(!compile_program_cached(&inc, "t", &c, Some(&dir)).unwrap().fragment.glsl.is_empty());
        // other combos are another entry
        let combos = BTreeMap::from([("FOO".to_string(), 1)]);
        assert!(!compile_program_cached(&source("* 0.5"), "t", &combos, Some(&dir)).unwrap().fragment.glsl.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_entries_are_ignored_and_failures_not_cached() {
        let dir = temp_dir("bad");
        let src = source("* 0.5");
        let c = BTreeMap::new();
        compile_program_cached(&src, "t", &c, Some(&dir)).unwrap();
        for e in std::fs::read_dir(&dir).unwrap() {
            std::fs::write(e.unwrap().path(), b"garbage").unwrap();
        }
        assert!(!compile_program_cached(&src, "t", &c, Some(&dir)).unwrap().vertex.glsl.is_empty());
        assert!(compile_program_cached(&MapSource::default(), "missing", &c, Some(&dir)).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
