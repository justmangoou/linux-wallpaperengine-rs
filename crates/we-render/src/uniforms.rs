//! Built-in engine uniforms and std140 packing.

use glam::{Mat4, Vec2};
use std::collections::{BTreeMap, HashMap};
use we_scene::{Setting, Value};
use we_shader::UniformDecl;

pub struct Frame {
    pub time: f32,
    pub ambient: [f32; 3],
    pub skylight: [f32; 3],
    pub brightness: f32,
    pub alpha: f32,
    pub color: [f32; 3],
    pub mvp: Mat4,
    pub model: Mat4,
    pub scene_size: Vec2,
    pub tex_res: HashMap<u32, [f32; 4]>,
    /// Per-draw uniforms that override the built-ins (particle matrices, render vars, ...).
    pub extra: Vec<(&'static str, U)>,
    /// System-output spectrum for `g_AudioSpectrum*` (silence when `None`).
    pub audio: Option<we_audio::Bands>,
}

#[derive(Debug, Clone)]
pub enum U {
    V(Value),
    M4(Mat4),
    M3([[f32; 3]; 3]),
    /// A float array uniform (audio spectrum).
    Arr(Vec<f32>),
}

fn builtin(name: &str, f: &Frame) -> Option<U> {
    if let Some((_, u)) = f.extra.iter().find(|(n, _)| *n == name) {
        return Some(u.clone());
    }
    let v = |x: Value| Some(U::V(x));
    match name {
        "g_LightAmbientColor" => v(Value::Vec3(f.ambient)),
        "g_LightSkylightColor" => v(Value::Vec3(f.skylight)),
        "g_Brightness" => v(Value::Float(f.brightness)),
        "g_UserAlpha" | "g_Alpha" => v(Value::Float(f.alpha)),
        "g_Color" | "g_CompositeColor" => v(Value::Vec3(f.color)),
        "g_Color4" => v(Value::Vec4([f.color[0], f.color[1], f.color[2], f.alpha])),
        "g_Time" => v(Value::Float(f.time)),
        "g_Daytime" => v(Value::Float(0.5)),
        "g_ModelViewProjectionMatrix" | "g_EffectModelViewProjectionMatrix" => Some(U::M4(f.mvp)),
        "g_ModelViewProjectionMatrixInverse" => Some(U::M4(f.mvp.inverse())),
        "g_ModelMatrix" | "g_EffectModelMatrix" => Some(U::M4(f.model)),
        "g_NormalModelMatrix" => Some(U::M3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]])),
        "g_ViewProjectionMatrix" | "g_EffectTextureProjectionMatrix" | "g_EffectTextureProjectionMatrixInverse" => {
            Some(U::M4(Mat4::IDENTITY))
        }
        // the centre of the screen: at zero, `depthparallax` acts as with the pointer in a far corner
        "g_PointerPosition" | "g_PointerPositionLast" | "g_ParallaxPosition" => v(Value::Vec2([0.5, 0.5])),
        "g_TexelSize" => v(Value::Vec2([1.0 / f.scene_size.x, 1.0 / f.scene_size.y])),
        "g_TexelSizeHalf" => v(Value::Vec2([0.5 / f.scene_size.x, 0.5 / f.scene_size.y])),
        "g_TextureReductionScale" => v(Value::Float(1.0)),
        _ => {
            // g_TextureNResolution / Rotation / Translation
            let rest = name.strip_prefix("g_Texture")?;
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            let n: u32 = digits.parse().ok()?;
            match &rest[digits.len()..] {
                "Resolution" => f.tex_res.get(&n).map(|r| U::V(Value::Vec4(*r))),
                "Rotation" => v(Value::Vec4([0.0; 4])),
                "Translation" => v(Value::Vec2([0.0; 2])),
                _ => None,
            }
        }
    }
}

/// Built-ins win over constants, constants over annotation defaults (matches upstream).
pub fn value_for(u: &UniformDecl, constants: &BTreeMap<String, Setting>, f: &Frame) -> Option<U> {
    if let Some(rest) = u.name.strip_prefix("g_AudioSpectrum") {
        return Some(U::Arr(spectrum_uniform(rest, f.audio.as_ref())));
    }
    if let Some(b) = builtin(&u.name, f) {
        return Some(b);
    }
    let key = u.material.as_deref().unwrap_or(&u.name);
    if let Some(s) = constants.get(key).or_else(|| constants.get(&u.name)) {
        return Some(U::V(s.value.clone()));
    }
    u.default.as_ref().map(|j| U::V(Value::parse(j, false)))
}

/// `rest` is what follows `g_AudioSpectrum`: `16Left`, `32Right`, `64Left`, ...
fn spectrum_uniform(rest: &str, bands: Option<&we_audio::Bands>) -> Vec<f32> {
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let n = digits.parse::<usize>().unwrap_or(16).clamp(1, we_audio::BANDS);
    let Some(b) = bands else { return vec![0.0; n] };
    let channel = if rest.ends_with("Right") { &b.right } else { &b.left };
    we_audio::Bands::resample(channel, n)
}

fn put(buf: &mut [u8], off: usize, vals: &[f32]) {
    for (i, v) in vals.iter().enumerate() {
        let o = off + i * 4;
        if o + 4 <= buf.len() {
            buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn put_i(buf: &mut [u8], off: usize, v: i32) {
    if off + 4 <= buf.len() {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
}

pub fn write_uniform(buf: &mut [u8], d: &UniformDecl, u: &U) {
    let off = d.offset as usize;
    if d.array_len.is_some() {
        // arrays (audio spectrum etc.): scalar broadcast is enough for now
        let stride = d.array_stride.unwrap_or(16) as usize;
        let n = d.array_len.unwrap_or(0) as usize;
        match u {
            U::Arr(a) => {
                for (i, v) in a.iter().take(n).enumerate() {
                    put(buf, off + i * stride, &[*v]);
                }
            }
            U::V(v) => {
                for i in 0..n {
                    put(buf, off + i * stride, &[v.as_f32()]);
                }
            }
            _ => {}
        }
        return;
    }
    match (d.ty.as_str(), u) {
        ("float", U::V(v)) => put(buf, off, &[v.as_f32()]),
        ("int", U::V(v)) => put_i(buf, off, v.as_f32() as i32),
        ("uint", U::V(v)) => put_i(buf, off, v.as_f32() as u32 as i32),
        ("bool", U::V(v)) => put_i(buf, off, v.as_bool() as i32),
        ("vec2", U::V(v)) => put(buf, off, &v.as_vec2()),
        ("vec3", U::V(v)) => put(buf, off, &v.as_vec3()),
        ("vec4", U::V(v)) => put(buf, off, &v.as_vec4()),
        ("mat4", U::M4(m)) => put(buf, off, &m.to_cols_array()),
        ("mat3", U::M3(m)) => {
            for (c, col) in m.iter().enumerate() {
                put(buf, off + c * 16, col);
            }
        }
        ("mat3", U::M4(m)) => {
            let a = m.to_cols_array_2d();
            for (c, col) in a.iter().take(3).enumerate() {
                put(buf, off + c * 16, &[col[0], col[1], col[2]]);
            }
        }
        ("mat4", U::V(_)) | ("mat3", U::V(_)) => {}
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spectrum_uniforms_follow_their_name() {
        let mut b = we_audio::Bands::default();
        b.left[..4].fill(0.8);
        b.right[63] = 1.0;
        // the array size comes from the name, the channel from its end
        assert_eq!(spectrum_uniform("16Left", Some(&b)).len(), 16);
        assert_eq!(spectrum_uniform("16Left", Some(&b))[0], 0.8);
        assert_eq!(spectrum_uniform("16Right", Some(&b))[15], 0.25);
        assert_eq!(spectrum_uniform("64Right", Some(&b))[63], 1.0);
        assert_eq!(spectrum_uniform("32Left", Some(&b)).len(), 32);
        // no audio: silence of the right length
        assert_eq!(spectrum_uniform("64Left", None), vec![0.0; 64]);
    }
}
