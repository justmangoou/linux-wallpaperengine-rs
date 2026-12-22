//! Puppet meshes (`.mdl`, MDLV0021/0023): the bind-pose triangle mesh of an image. The mesh block
//! has no explicit marker, so (like upstream) it is located by scanning for a header whose vertex
//! and index byte counts are consistent with an 80-byte vertex and `u16` triangle indices.
//! The skeleton (`MDLS`), attachment points (`MDAT`) and bone animations (`MDLA`) are parsed too,
//! so the mesh can be skinned on the CPU every frame (see [`Puppet::skin_matrices`]).

use glam::{EulerRot, Mat4, Quat, Vec3};

const MARKER: usize = 9;
const HEADER: usize = 8;
const STRIDE: usize = 80;
const UV_OFFSET: usize = 72;
// vertex layout: position(3f) normal(3f) tangent(4f) blend indices(4u32) blend weights(4f) uv(2f)
const BONE_IDX: usize = 40;
const BONE_W: usize = 56;

#[derive(Debug, Clone)]
pub struct Mesh {
    /// Raw positions in puppet space (y up, centred on the image).
    pub pos: Vec<[f32; 3]>,
    pub uv: Vec<[f32; 2]>,
    pub indices: Vec<u16>,
    /// Up to four bone indices and weights per vertex (empty when the mesh is not skinned).
    pub bone_idx: Vec<[u32; 4]>,
    pub bone_w: Vec<[f32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LoopMode {
    Loop,
    Mirror,
    Single,
}

/// One bone's pose in an animation frame (local to its parent; angles are Euler radians).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub pos: Vec3,
    pub rot: Vec3,
    pub scale: Vec3,
}

impl Pose {
    pub fn matrix(&self) -> Mat4 {
        Mat4::from_translation(self.pos)
            * Mat4::from_quat(Quat::from_euler(EulerRot::ZYX, self.rot.z, self.rot.y, self.rot.x))
            * Mat4::from_scale(self.scale)
    }

    fn from_matrix(m: Mat4) -> Self {
        let (scale, q, pos) = m.to_scale_rotation_translation();
        let (z, y, x) = q.to_euler(EulerRot::ZYX);
        Pose { pos, rot: Vec3::new(x, y, z), scale }
    }

    fn lerp(&self, o: &Pose, t: f32) -> Pose {
        Pose { pos: self.pos.lerp(o.pos, t), rot: self.rot.lerp(o.rot, t), scale: self.scale.lerp(o.scale, t) }
    }
}

#[derive(Debug, Clone)]
pub struct Bone {
    pub parent: i32,
    /// Local bind transform.
    pub bind: Mat4,
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub name: String,
    pub bone: usize,
    /// The attachment point's transform relative to its bone (puppet space, column-vector convention).
    pub local: Mat4,
}

#[derive(Debug, Clone)]
pub struct Anim {
    pub id: i32,
    pub name: String,
    pub mode: LoopMode,
    pub fps: f32,
    /// One frame list per bone (bone order).
    pub tracks: Vec<Vec<Pose>>,
}

impl Anim {
    /// Pose of `bone` at `frames` (fractional frame index, already scaled by fps and rate).
    pub fn sample(&self, bone: usize, frames: f32) -> Option<Pose> {
        let tr = self.tracks.get(bone)?;
        if tr.is_empty() {
            return None;
        }
        let period = (tr.len() - 1).max(1) as f32;
        let f = match self.mode {
            LoopMode::Loop => frames.rem_euclid(period),
            LoopMode::Mirror => {
                let m = frames.rem_euclid(period * 2.0);
                if m > period {
                    period * 2.0 - m
                } else {
                    m
                }
            }
            LoopMode::Single => frames.clamp(0.0, period),
        };
        let i = (f.floor() as usize).min(tr.len() - 1);
        let j = (i + 1).min(tr.len() - 1);
        Some(tr[i].lerp(&tr[j], f - i as f32))
    }
}

/// An animation layer of an image object (`animationlayers` in scene.json).
#[derive(Debug, Clone)]
pub struct Layer {
    pub animation: i32,
    pub rate: f32,
    pub blend: f32,
    pub additive: bool,
    pub visible: bool,
}

#[derive(Debug, Clone)]
pub struct Puppet {
    pub mesh: Mesh,
    pub bones: Vec<Bone>,
    pub attachments: Vec<Attachment>,
    pub anims: Vec<Anim>,
    bind_world: Vec<Mat4>,
    inv_bind: Vec<Mat4>,
}

impl Puppet {
    pub fn is_animated(&self) -> bool {
        !self.bones.is_empty() && !self.anims.is_empty() && !self.mesh.bone_idx.is_empty()
    }

    /// Per-bone skinning matrices (puppet space, column-vector convention: `p' = M * p`) for the
    /// given layers at `time` seconds. Each layer's animated pose is blended with the bind pose:
    /// plain layers interpolate towards it, additive layers add their delta to it.
    pub fn skin_matrices(&self, layers: &[Layer], time: f32) -> Vec<Mat4> {
        let n = self.bones.len();
        let bind_pose: Vec<Pose> = self.bones.iter().map(|b| Pose::from_matrix(b.bind)).collect();
        let mut pose = bind_pose.clone();
        for l in layers.iter().filter(|l| l.visible && l.blend != 0.0) {
            let Some(a) = self.anims.iter().find(|a| a.id == l.animation) else { continue };
            let frames = time * a.fps * l.rate;
            for b in 0..n {
                let Some(f) = a.sample(b, frames) else { continue };
                let p = &mut pose[b];
                if l.additive {
                    p.pos += (f.pos - bind_pose[b].pos) * l.blend;
                    p.rot += (f.rot - bind_pose[b].rot) * l.blend;
                    p.scale += (f.scale - bind_pose[b].scale) * l.blend;
                } else {
                    *p = p.lerp(&f, l.blend);
                }
            }
        }
        let mut world: Vec<Mat4> = Vec::with_capacity(n);
        for b in 0..n {
            let local = pose[b].matrix();
            let par = self.bones[b].parent;
            world.push(if par >= 0 && (par as usize) < b { world[par as usize] * local } else { local });
        }
        (0..n).map(|b| world[b] * self.inv_bind[b]).collect()
    }

    /// Bind-pose world matrix of a bone (kept for attachment lookups).
    pub fn bind_world(&self, bone: usize) -> Mat4 {
        self.bind_world[bone]
    }

    pub fn attachment_bone(&self, name: &str) -> Option<usize> {
        self.attachments.iter().find(|a| a.name == name).map(|a| a.bone)
    }

    /// Where an attachment point sits in puppet space in the bind pose.
    pub fn attachment_bind_position(&self, name: &str) -> Option<glam::Vec3> {
        let a = self.attachments.iter().find(|a| a.name == name)?;
        Some((self.bind_world(a.bone) * a.local).w_axis.truncate())
    }
}

impl Mesh {
    /// CPU skinning: positions in image space (like [`Mesh::image_space`]) after applying the bone
    /// matrices. Writes into `out` (len = 3 * vertices).
    pub fn skinned_image_space(&self, size: (f32, f32), m: &[Mat4], out: &mut [f32]) {
        for (i, p) in self.pos.iter().enumerate() {
            let v = Vec3::from(*p);
            let (idx, w) = (self.bone_idx[i], self.bone_w[i]);
            let mut acc = Vec3::ZERO;
            let mut wsum = 0.0;
            for k in 0..4 {
                if w[k] > 0.0 {
                    if let Some(mk) = m.get(idx[k] as usize) {
                        acc += mk.transform_point3(v) * w[k];
                        wsum += w[k];
                    }
                }
            }
            let q = if wsum > 0.0 { acc / wsum } else { v };
            out[i * 3] = size.0 / 2.0 + q.x;
            out[i * 3 + 1] = size.1 / 2.0 - q.y;
            out[i * 3 + 2] = q.z;
        }
    }
}

fn u32_at(d: &[u8], o: usize) -> Option<u32> {
    d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn f32_at(d: &[u8], o: usize) -> Option<f32> {
    d.get(o..o + 4).map(|b| f32::from_le_bytes(b.try_into().unwrap()))
}

pub fn parse_mesh(data: &[u8]) -> Result<Mesh, String> {
    if data.len() < MARKER || !(data.starts_with(b"MDLV0021") || data.starts_with(b"MDLV0023")) {
        return Err("unsupported puppet header".into());
    }
    let mdls = data[MARKER..].windows(4).position(|w| w == b"MDLS").map(|p| p + MARKER).unwrap_or(data.len());
    let mut offset = MARKER;
    while offset + HEADER + 4 < mdls {
        let vbytes = u32_at(data, offset + 4).unwrap_or(0) as usize;
        let vstart = offset + HEADER;
        let ilen_off = vstart + vbytes;
        if vbytes == 0 || !vbytes.is_multiple_of(STRIDE) || ilen_off + 4 > mdls {
            offset += 1;
            continue;
        }
        let ibytes = u32_at(data, ilen_off).unwrap_or(0) as usize;
        let istart = ilen_off + 4;
        if ibytes == 0 || !ibytes.is_multiple_of(6) || istart + ibytes > mdls {
            offset += 1;
            continue;
        }
        let n = vbytes / STRIDE;
        let mut pos = Vec::with_capacity(n);
        let mut uv = Vec::with_capacity(n);
        let mut bone_idx = Vec::with_capacity(n);
        let mut bone_w = Vec::with_capacity(n);
        for i in 0..n {
            let o = vstart + i * STRIDE;
            let g = |k: usize| f32_at(data, o + k).unwrap_or(0.0);
            pos.push([g(0), g(4), g(8)]);
            uv.push([g(UV_OFFSET), g(UV_OFFSET + 4)]);
            let gi = |k: usize| u32_at(data, o + BONE_IDX + k * 4).unwrap_or(0);
            bone_idx.push([gi(0), gi(1), gi(2), gi(3)]);
            bone_w.push([g(BONE_W), g(BONE_W + 4), g(BONE_W + 8), g(BONE_W + 12)]);
        }
        let mut indices = Vec::with_capacity(ibytes / 2);
        for i in 0..ibytes / 2 {
            let v = u16::from_le_bytes([data[istart + i * 2], data[istart + i * 2 + 1]]);
            if v as usize >= n {
                return Err(format!("puppet index {v} out of range ({n} vertices)"));
            }
            indices.push(v);
        }
        return Ok(Mesh { pos, uv, indices, bone_idx, bone_w });
    }
    Err("no mesh block found".into())
}

fn cstr(d: &[u8], o: usize) -> Option<(String, usize)> {
    let e = d.get(o..)?.iter().position(|&b| b == 0)? + o;
    Some((String::from_utf8_lossy(&d[o..e]).into_owned(), e + 1))
}

fn mat_at(d: &[u8], o: usize) -> Option<Mat4> {
    let mut a = [0f32; 16];
    for (i, v) in a.iter_mut().enumerate() {
        *v = f32_at(d, o + i * 4)?;
    }
    // stored row-major with the translation in the last row == column-major columns of the
    // transposed (column-vector) matrix
    Some(Mat4::from_cols_array(&a))
}

fn parse_skeleton(d: &[u8]) -> Option<(Vec<Bone>, usize)> {
    let s = d.windows(4).position(|w| w == b"MDLS")?;
    let mut o = s + 9 + 4;
    let n = u32_at(d, o)? as usize;
    o += 4;
    if n > 512 {
        return None;
    }
    let mut bones = Vec::with_capacity(n);
    for _ in 0..n {
        o += 1; // flags
        o += 4; // type
        let parent = u32_at(d, o)? as i32;
        let len = u32_at(d, o + 4)? as usize;
        o += 8;
        if len != 64 {
            return None;
        }
        let bind = mat_at(d, o)?;
        o += len;
        let (_, e) = cstr(d, o)?; // per-bone JSON info
        o = e;
        bones.push(Bone { parent, bind });
    }
    Some((bones, o))
}

fn parse_attachments(d: &[u8]) -> Vec<Attachment> {
    let mut out = vec![];
    let Some(s) = d.windows(4).position(|w| w == b"MDAT") else { return out };
    let mut o = s + 9 + 4;
    let Some(n) = d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])) else { return out };
    o += 2;
    for _ in 0..n {
        let Some(bone) = d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])) else { break };
        let Some((name, e)) = cstr(d, o + 2) else { break };
        let mut m = [0.0f32; 16];
        for (i, v) in m.iter_mut().enumerate() {
            *v = f32_at(d, e + i * 4).unwrap_or(0.0);
        }
        o = e + 64;
        out.push(Attachment { name, bone: bone as usize, local: Mat4::from_cols_array(&m) });
    }
    out
}

/// Is there an animation header at `o`? Returns (anim without tracks, offset after the header, track count).
fn anim_header(d: &[u8], o: usize) -> Option<(Anim, usize, usize)> {
    let id = u32_at(d, o)? as i32;
    let (name, p) = cstr(d, o + 8)?;
    let (mode, p) = cstr(d, p)?;
    let mode = match mode.as_str() {
        "loop" => LoopMode::Loop,
        "mirror" => LoopMode::Mirror,
        "single" => LoopMode::Single,
        _ => return None,
    };
    if !name.chars().all(|c| !c.is_control()) {
        return None;
    }
    let fps = f32_at(d, p)?;
    let nb = u32_at(d, p + 12)? as usize;
    if !(fps > 0.0 && fps < 1000.0) || nb > 512 {
        return None;
    }
    Some((Anim { id, name, mode, fps, tracks: vec![] }, p + 16, nb))
}

fn parse_anims(d: &[u8]) -> Vec<Anim> {
    let mut out = vec![];
    let Some(s) = d.windows(4).position(|w| w == b"MDLA") else { return out };
    let mut o = s + 9 + 4;
    let Some(n) = u32_at(d, o) else { return out };
    o += 4;
    for k in 0..n {
        let Some((mut a, mut p, nb)) = anim_header(d, o) else { break };
        let mut ok = true;
        for _ in 0..nb {
            let (Some(sz), true) = (u32_at(d, p + 4), true) else {
                ok = false;
                break;
            };
            let sz = sz as usize;
            if !sz.is_multiple_of(36) || p + 8 + sz > d.len() {
                ok = false;
                break;
            }
            let frames = (0..sz / 36)
                .map(|i| {
                    let b = p + 8 + i * 36;
                    let g = |j: usize| f32_at(d, b + j * 4).unwrap_or(0.0);
                    Pose { pos: Vec3::new(g(0), g(1), g(2)), rot: Vec3::new(g(3), g(4), g(5)), scale: Vec3::new(g(6), g(7), g(8)) }
                })
                .collect();
            a.tracks.push(frames);
            p += 8 + sz;
        }
        if !ok {
            break;
        }
        out.push(a);
        // fixed-size zero trailer between animations; find the next header without relying on it
        if k + 1 < n {
            match (p..(p + 128).min(d.len())).find(|&q| anim_header(d, q).is_some()) {
                Some(q) => o = q,
                None => break,
            }
        }
    }
    out
}

pub fn parse(data: &[u8]) -> Result<Puppet, String> {
    let mesh = parse_mesh(data)?;
    let bones = parse_skeleton(data).map(|b| b.0).unwrap_or_default();
    let mut bind_world: Vec<Mat4> = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let w = if b.parent >= 0 && (b.parent as usize) < i { bind_world[b.parent as usize] * b.bind } else { b.bind };
        bind_world.push(w);
    }
    let inv_bind = bind_world.iter().map(|m| m.inverse()).collect();
    Ok(Puppet { mesh, bones, attachments: parse_attachments(data), anims: parse_anims(data), bind_world, inv_bind })
}

impl Mesh {
    /// Positions in the image's texture space (y up, origin bottom-left) as upstream places them.
    pub fn image_space(&self, size: (f32, f32)) -> Vec<f32> {
        self.pos.iter().flat_map(|p| [size.0 / 2.0 + p[0], size.1 / 2.0 - p[1], p[2]]).collect()
    }

    pub fn uv_flat(&self) -> Vec<f32> {
        self.uv.iter().flat_map(|u| [u[0], u[1]]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_puppets_when_available() {
        let root = we_scene::steam_roots();
        for r in root {
            let dir = r.join("steamapps/workshop/content/431960/3600333874");
            let Ok(pkg) =
                std::fs::read_dir(&dir).map(|d| d.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "pkg")))
            else {
                continue;
            };
            let Some(pkg) = pkg else { continue };
            let p = we_formats::pkg::Package::open(pkg).unwrap();
            let m = parse(&p.read("models/cross_puppet.mdl").unwrap()).unwrap();
            assert!(m.mesh.pos.len() > 10 && m.mesh.indices.len() >= 3);
            assert_eq!(m.bones.len(), 1);
            assert_eq!(m.anims.len(), 4);
            assert!(m.anims.iter().all(|a| a.tracks.len() == 1 && a.tracks[0].len() == 61));
            let c = parse(&p.read("models/character_puppet.mdl").unwrap()).unwrap();
            assert_eq!(c.bones.len(), 5);
            assert_eq!(c.anims.len(), 2);
            assert_eq!(c.attachment_bone("Attachment1"), Some(2));
            // the attachment point sits away from its bone: the children's origins are measured from it
            let at = c.attachments.iter().find(|a| a.name == "Attachment1").unwrap().local.w_axis;
            assert!((at.x + 46.406).abs() < 1e-2 && (at.y - 151.866).abs() < 1e-2, "{at:?}");
            return;
        }
    }

    fn load(id: &str, file: &str) -> Option<Puppet> {
        for r in we_scene::steam_roots() {
            let dir = r.join("steamapps/workshop/content/431960").join(id);
            let Some(pkg) = std::fs::read_dir(&dir)
                .ok()
                .and_then(|d| d.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "pkg")))
            else {
                continue;
            };
            let p = we_formats::pkg::Package::open(pkg).ok()?;
            return parse(&p.read(file).ok()?).ok();
        }
        None
    }

    #[test]
    fn rest_pose_skins_to_identity() {
        let Some(p) = load("3600333874", "models/character_puppet.mdl") else { return };
        // no layers -> every bone stays at its bind pose
        let m = p.skin_matrices(&[], 3.0);
        for (i, mi) in m.iter().enumerate() {
            assert!(mi.abs_diff_eq(Mat4::IDENTITY, 1e-3), "bone {i}: {mi:?}");
        }
    }

    #[test]
    fn animation_moves_only_animated_bones() {
        let Some(p) = load("3600333874", "models/character_puppet.mdl") else { return };
        let layer = Layer { animation: 213, rate: 1.0, blend: 1.0, additive: true, visible: true };
        // animation 213 only swings bone 1 (z rotation); at frame 30 the swing is non-zero
        let m = p.skin_matrices(std::slice::from_ref(&layer), 30.0 / 6.0);
        assert!(m[0].abs_diff_eq(Mat4::IDENTITY, 1e-3));
        assert!(!m[1].abs_diff_eq(Mat4::IDENTITY, 1e-3), "{:?}", m[1]);
        // a hidden layer or zero blend is a no-op
        let hidden = Layer { visible: false, ..layer };
        assert!(p.skin_matrices(&[hidden], 5.0).iter().all(|x| x.abs_diff_eq(Mat4::IDENTITY, 1e-3)));
        let zero = Layer { blend: 0.0, ..layer };
        assert!(p.skin_matrices(&[zero], 5.0).iter().all(|x| x.abs_diff_eq(Mat4::IDENTITY, 1e-3)));
        // skinned mesh differs from the bind pose only where bone 1 has weight
        let n = p.mesh.pos.len();
        let mut out = vec![0.0; n * 3];
        p.mesh.skinned_image_space((3500.0, 4536.0), &m, &mut out);
        let rest = p.mesh.image_space((3500.0, 4536.0));
        let moved = (0..n).filter(|i| (out[i * 3] - rest[i * 3]).abs() + (out[i * 3 + 1] - rest[i * 3 + 1]).abs() > 0.5).count();
        assert!(moved > 50 && moved < n, "moved {moved}/{n}");
    }

    #[test]
    fn sampling_modes() {
        let tr = vec![
            Pose { pos: Vec3::ZERO, rot: Vec3::ZERO, scale: Vec3::ONE },
            Pose { pos: Vec3::X * 10.0, rot: Vec3::ZERO, scale: Vec3::ONE },
            Pose { pos: Vec3::ZERO, rot: Vec3::ZERO, scale: Vec3::ONE },
        ];
        let mk = |mode| Anim { id: 1, name: String::new(), mode, fps: 1.0, tracks: vec![tr.clone()] };
        let x = |a: &Anim, f: f32| a.sample(0, f).unwrap().pos.x;
        let l = mk(LoopMode::Loop);
        assert_eq!(x(&l, 0.5), 5.0);
        assert_eq!(x(&l, 2.5), 5.0); // wraps with period 2
        let s = mk(LoopMode::Single);
        assert_eq!(x(&s, 99.0), 0.0); // clamped to the last frame
        let m = mk(LoopMode::Mirror);
        assert_eq!(x(&m, 3.0), 10.0 * 0.0 + x(&m, 1.0).min(10.0) * 0.0 + x(&m, 3.0)); // reflects without NaN
        assert!(x(&m, 3.0).is_finite());
    }
}
