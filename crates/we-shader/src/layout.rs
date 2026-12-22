//! std140 packing for the loose `uniform T name;` declarations we gather into UBOs.

fn round_up(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

/// (alignment, size) of one non-array element under std140.
fn base(ty: &str) -> Option<(u32, u32)> {
    Some(match ty {
        "float" | "int" | "uint" | "bool" => (4, 4),
        "vec2" | "ivec2" | "uvec2" | "bvec2" => (8, 8),
        "vec3" | "ivec3" | "uvec3" | "bvec3" => (16, 12),
        "vec4" | "ivec4" | "uvec4" | "bvec4" => (16, 16),
        _ => {
            // matCxR: C columns of R rows; each column is padded to a vec4 slot.
            let t = ty.strip_prefix("mat")?;
            let (c, r) = match t.split_once('x') {
                Some((c, r)) => (c.parse::<u32>().ok()?, r.parse::<u32>().ok()?),
                None => {
                    let n = t.parse::<u32>().ok()?;
                    (n, n)
                }
            };
            if !(2..=4).contains(&c) || !(2..=4).contains(&r) {
                return None;
            }
            (16, c * 16)
        }
    })
}

/// Placement of one member: `(offset, size, array_stride)`; `size` covers the whole array.
pub struct Placed {
    pub offset: u32,
    pub size: u32,
    pub stride: Option<u32>,
}

/// Lay out `(type, array_len)` members in order; returns placements and the block size.
pub fn pack(members: &[(&str, Option<u32>)]) -> Option<(Vec<Placed>, u32)> {
    let mut cur = 0u32;
    let mut out = Vec::with_capacity(members.len());
    for &(ty, arr) in members {
        let (a, s) = base(ty)?;
        match arr {
            None => {
                let off = round_up(cur, a);
                out.push(Placed { offset: off, size: s, stride: None });
                cur = off + s;
            }
            Some(n) => {
                // arrays: element stride and base alignment rounded up to vec4
                let stride = round_up(s, 16);
                let off = round_up(cur, round_up(a, 16));
                out.push(Placed { offset: off, size: stride * n, stride: Some(stride) });
                cur = off + stride * n;
            }
        }
    }
    Some((out, round_up(cur, 16)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn std140_basics() {
        let (p, size) = pack(&[("vec3", None), ("float", None), ("vec2", None), ("mat4", None), ("float", Some(3))]).unwrap();
        assert_eq!(p[0].offset, 0);
        assert_eq!(p[1].offset, 12); // float packs into vec3's tail
        assert_eq!(p[2].offset, 16);
        assert_eq!(p[3].offset, 32);
        assert_eq!(p[4].offset, 96);
        assert_eq!(p[4].stride, Some(16));
        assert_eq!(size, 96 + 48);
    }

    #[test]
    fn matrix_arrays() {
        let (p, size) = pack(&[("mat4x3", Some(2))]).unwrap();
        assert_eq!(p[0].stride, Some(64));
        assert_eq!(size, 128);
    }
}
