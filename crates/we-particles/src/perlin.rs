//! 3D gradient noise with analytic derivatives (Perlin's improved noise), used for curl-noise turbulence.
//! One evaluation yields the value and its gradient, which is what curl needs; finite differences would
//! cost eight more evaluations per potential.

use glam::Vec3;
use rand::{rngs::SmallRng, seq::SliceRandom, SeedableRng};
use wide::f32x8;

/// Turbulence field used by the simulation.
///
/// The default is the own analytic-gradient Perlin below (3 evaluations per curl). `--disable-fast-noise` selects the
/// `noise` crate's Perlin with central differences (12 evaluations, ~3x slower, different noise values: sparse
/// particle pixels move).
static FAST_NOISE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Choose the noise for particle systems created from now on (`--disable-fast-noise` turns the fast one off).
pub fn set_fast_noise(on: bool) {
    FAST_NOISE.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub enum Field {
    Reference(Box<noise::Perlin>),
    Fast(Box<Perlin>),
}

impl Field {
    pub fn new(seed: u64) -> Self {
        if FAST_NOISE.load(std::sync::atomic::Ordering::Relaxed) {
            Self::Fast(Box::new(Perlin::new(seed)))
        } else {
            Self::Reference(Box::new(noise::Perlin::new(seed as u32)))
        }
    }

    /// [`Field::curl`] of eight points at once (the fast field does them together in SIMD, with the same results).
    pub fn curl8(&self, p: &[Vec3; 8]) -> [Vec3; 8] {
        match self {
            Self::Fast(n) => n.curl8(p),
            Self::Reference(n) => p.map(|p| reference_curl(n, p)),
        }
    }

    pub fn curl(&self, p: Vec3) -> Vec3 {
        match self {
            Self::Fast(n) => n.curl(p),
            Self::Reference(n) => reference_curl(n, p),
        }
    }
}

/// Divergence-free noise field: curl of three decorrelated potentials, differentiated numerically.
fn reference_curl(n: &noise::Perlin, p: Vec3) -> Vec3 {
    use noise::NoiseFn;
    let e = 0.01f64;
    let f = |ofs: f64, x: f64, y: f64, z: f64| n.get([x + ofs, y + ofs * 1.7, z - ofs * 0.6]);
    let (x, y, z) = (p.x as f64, p.y as f64, p.z as f64);
    let dy = |o| (f(o, x, y + e, z) - f(o, x, y - e, z)) / (2.0 * e);
    let dz = |o| (f(o, x, y, z + e) - f(o, x, y, z - e)) / (2.0 * e);
    let dx = |o| (f(o, x + e, y, z) - f(o, x - e, y, z)) / (2.0 * e);
    Vec3::new((dy(31.4) - dz(17.2)) as f32, (dz(0.0) - dx(31.4)) as f32, (dx(17.2) - dy(0.0)) as f32)
}

pub struct Perlin {
    perm: [u8; 512],
}

/// The 12 edge-midpoint gradients of Perlin's improved noise (4 repeated to make 16).
const GRADS: [[f32; 3]; 16] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [0.0, -1.0, 1.0],
    [0.0, -1.0, -1.0],
];

impl Perlin {
    pub fn new(seed: u64) -> Self {
        let mut p: Vec<u8> = (0..=255).collect();
        p.shuffle(&mut SmallRng::seed_from_u64(seed));
        let mut perm = [0u8; 512];
        for i in 0..512 {
            perm[i] = p[i & 255];
        }
        Self { perm }
    }

    /// One corner on its own: the reference for [`Self::corner_grads`].
    #[cfg(test)]
    fn grad(&self, ix: i32, iy: i32, iz: i32) -> Vec3 {
        let (x, y, z) = ((ix & 255) as usize, (iy & 255) as usize, (iz & 255) as usize);
        let h = self.perm[self.perm[self.perm[x] as usize + y] as usize + z] as usize & 15;
        Vec3::from_array(GRADS[h])
    }

    /// The gradients at the eight corners of the cell `(ix, iy, iz)`, in the order a, b (+x), c (+y), d (+x+y), e (+z),
    /// f (+x+z), g (+y+z), h (+x+y+z). The permutation lookups the corners share are done once.
    #[inline]
    fn corner_grads(&self, ix: i32, iy: i32, iz: i32) -> [Vec3; 8] {
        let p = |i: usize| self.perm[i] as usize;
        let (x0, y0, z0) = ((ix & 255) as usize, (iy & 255) as usize, (iz & 255) as usize);
        let (x1, y1, z1) = ((x0 + 1) & 255, (y0 + 1) & 255, (z0 + 1) & 255);
        let (px0, px1) = (p(x0), p(x1));
        let (a0, a1, b0, b1) = (p(px0 + y0), p(px0 + y1), p(px1 + y0), p(px1 + y1));
        let g = |h: usize| Vec3::from_array(GRADS[self.perm[h] as usize & 15]);
        [g(a0 + z0), g(b0 + z0), g(a1 + z0), g(b1 + z0), g(a0 + z1), g(b0 + z1), g(a1 + z1), g(b1 + z1)]
    }

    /// Noise value and gradient at `p`.
    pub fn value_grad(&self, p: Vec3) -> (f32, Vec3) {
        // the lattice repeats every 256 cells, so wrapping is exact and keeps f32 precision when a time-scrolled
        // coordinate grows for hours or days
        let p = Vec3::new(p.x.rem_euclid(256.0), p.y.rem_euclid(256.0), p.z.rem_euclid(256.0));
        let i = p.floor();
        let f = p - i;
        let (ix, iy, iz) = (i.x as i32, i.y as i32, i.z as i32);
        let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
        let du = 30.0 * f * f * (f - 1.0) * (f - 1.0);

        let [ga, gb, gc, gd, ge, gf, gg, gh] = self.corner_grads(ix, iy, iz);

        let va = ga.dot(f);
        let vb = gb.dot(f - Vec3::X);
        let vc = gc.dot(f - Vec3::Y);
        let vd = gd.dot(f - Vec3::new(1.0, 1.0, 0.0));
        let ve = ge.dot(f - Vec3::Z);
        let vf = gf.dot(f - Vec3::new(1.0, 0.0, 1.0));
        let vg = gg.dot(f - Vec3::new(0.0, 1.0, 1.0));
        let vh = gh.dot(f - Vec3::ONE);

        let k1 = vb - va;
        let k2 = vc - va;
        let k3 = ve - va;
        let k4 = va - vb - vc + vd;
        let k5 = va - vc - ve + vg;
        let k6 = va - vb - ve + vf;
        let k7 = -va + vb + vc - vd + ve - vf - vg + vh;

        let value = va + u.x * k1 + u.y * k2 + u.z * k3 + u.x * u.y * k4 + u.y * u.z * k5 + u.z * u.x * k6 + u.x * u.y * u.z * k7;
        let grad = ga
            + u.x * (gb - ga)
            + u.y * (gc - ga)
            + u.z * (ge - ga)
            + u.x * u.y * (ga - gb - gc + gd)
            + u.y * u.z * (ga - gc - ge + gg)
            + u.z * u.x * (ga - gb - ge + gf)
            + u.x * u.y * u.z * (-ga + gb + gc - gd + ge - gf - gg + gh)
            + du * Vec3::new(
                k1 + u.y * k4 + u.z * k6 + u.y * u.z * k7,
                k2 + u.z * k5 + u.x * k4 + u.z * u.x * k7,
                k3 + u.x * k6 + u.y * k5 + u.x * u.y * k7,
            );
        (value, grad)
    }

    /// The gradient of the noise at eight points. Every step is the one of [`Self::value_grad`] in the same order, so
    /// the results are bit for bit the same; only the lattice lookups are done one point at a time.
    fn grad8(&self, p: [f32x8; 3]) -> [f32x8; 3] {
        let c256 = f32x8::splat(256.0);
        let wrap = |x: f32x8| {
            // `rem_euclid(256.0)`; dividing by a power of two is exact, so this equals the float remainder
            let r = x - (x * f32x8::splat(1.0 / 256.0)).trunc() * c256;
            r.simd_lt(f32x8::ZERO).select(r + c256, r)
        };
        let p = p.map(wrap);
        let i = p.map(|x| x.floor());
        let f = [p[0] - i[0], p[1] - i[1], p[2] - i[2]];
        let cell = i.map(|x| x.trunc_int().to_array());

        // gradients of the eight corners, one array per corner and component
        let mut g = [[[0.0f32; 8]; 3]; 8];
        for l in 0..8 {
            let corners = self.corner_grads(cell[0][l], cell[1][l], cell[2][l]);
            for (c, v) in corners.iter().enumerate() {
                for a in 0..3 {
                    g[c][a][l] = v[a];
                }
            }
        }
        let g = g.map(|c| c.map(f32x8::from));
        let [ga, gb, gc, gd, ge, gf, gg, gh] = g;

        let one = f32x8::splat(1.0);
        let (fx, fy, fz) = (f[0], f[1], f[2]);
        let (fx1, fy1, fz1) = (fx - one, fy - one, fz - one);
        let u = f.map(|f| f * f * f * (f * (f * f32x8::splat(6.0) - f32x8::splat(15.0)) + f32x8::splat(10.0)));
        let du = f.map(|f| f32x8::splat(30.0) * f * f * (f - one) * (f - one));

        let dot = |g: [f32x8; 3], x: f32x8, y: f32x8, z: f32x8| g[0] * x + g[1] * y + g[2] * z;
        let va = dot(ga, fx, fy, fz);
        let vb = dot(gb, fx1, fy, fz);
        let vc = dot(gc, fx, fy1, fz);
        let vd = dot(gd, fx1, fy1, fz);
        let ve = dot(ge, fx, fy, fz1);
        let vf = dot(gf, fx1, fy, fz1);
        let vg = dot(gg, fx, fy1, fz1);
        let vh = dot(gh, fx1, fy1, fz1);

        let k1 = vb - va;
        let k2 = vc - va;
        let k3 = ve - va;
        let k4 = va - vb - vc + vd;
        let k5 = va - vc - ve + vg;
        let k6 = va - vb - ve + vf;
        let k7 = -va + vb + vc - vd + ve - vf - vg + vh;
        let (ux, uy, uz) = (u[0], u[1], u[2]);
        let k = [k1 + uy * k4 + uz * k6 + uy * uz * k7, k2 + uz * k5 + ux * k4 + uz * ux * k7, k3 + ux * k6 + uy * k5 + ux * uy * k7];

        [0, 1, 2].map(|c| {
            let (a, b, cc, d, e, ff, g_, h) = (ga[c], gb[c], gc[c], gd[c], ge[c], gf[c], gg[c], gh[c]);
            a + ux * (b - a)
                + uy * (cc - a)
                + uz * (e - a)
                + ux * uy * (a - b - cc + d)
                + uy * uz * (a - cc - e + g_)
                + uz * ux * (a - b - e + ff)
                + ux * uy * uz * (-a + b + cc - d + e - ff - g_ + h)
                + du[c] * k[c]
        })
    }

    /// [`Self::curl`] of eight points.
    pub fn curl8(&self, p: &[Vec3; 8]) -> [Vec3; 8] {
        let soa = |off: Vec3| {
            let q = p.map(|p| p + off);
            [0, 1, 2].map(|a| f32x8::from(q.map(|v| v[a])))
        };
        let g0 = self.grad8(soa(Vec3::ZERO));
        let g1 = self.grad8(soa(Vec3::new(31.4, 53.38, -18.84)));
        let g2 = self.grad8(soa(Vec3::new(17.2, 29.24, -10.32)));
        let (x, y, z) = ((g2[1] - g1[2]).to_array(), (g0[2] - g2[0]).to_array(), (g1[0] - g0[1]).to_array());
        std::array::from_fn(|i| Vec3::new(x[i], y[i], z[i]))
    }

    /// Divergence-free vector field: the curl of three decorrelated potentials.
    pub fn curl(&self, p: Vec3) -> Vec3 {
        let g0 = self.value_grad(p).1;
        let g1 = self.value_grad(p + Vec3::new(31.4, 53.38, -18.84)).1;
        let g2 = self.value_grad(p + Vec3::new(17.2, 29.24, -10.32)).1;
        Vec3::new(g2.y - g1.z, g0.z - g2.x, g1.x - g0.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_lookups_give_the_same_corner_gradients() {
        let n = Perlin::new(11);
        for i in -300..300i32 {
            let (ix, iy, iz) = (i * 7 - 3, i * 13 + 5, 255 - i * 3);
            let c = n.corner_grads(ix, iy, iz);
            let want = [(0, 0, 0), (1, 0, 0), (0, 1, 0), (1, 1, 0), (0, 0, 1), (1, 0, 1), (0, 1, 1), (1, 1, 1)];
            for (g, (dx, dy, dz)) in c.iter().zip(want) {
                assert_eq!(*g, n.grad(ix + dx, iy + dy, iz + dz), "cell {ix} {iy} {iz}");
            }
        }
    }

    #[test]
    fn eight_at_once_is_bit_for_bit_the_scalar_curl() {
        let n = Perlin::new(5);
        let mut state = 12345u32;
        let mut next = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) as f32 / (1u32 << 24) as f32
        };
        for round in 0..2000 {
            // small, negative, huge and time-scrolled coordinates
            let scale = [1.0, 40.0, 3000.0, 2.0e6][round % 4];
            let pts: [Vec3; 8] = std::array::from_fn(|_| Vec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * scale);
            let wide = n.curl8(&pts);
            for (p, w) in pts.iter().zip(wide) {
                let s = n.curl(*p);
                assert_eq!((s.x.to_bits(), s.y.to_bits(), s.z.to_bits()), (w.x.to_bits(), w.y.to_bits(), w.z.to_bits()), "at {p:?}");
            }
        }
    }

    #[test]
    fn gradient_matches_finite_differences() {
        let n = Perlin::new(7);
        let e = 1e-3;
        for p in [Vec3::new(0.3, 0.7, 0.1), Vec3::new(-2.4, 5.5, 3.3), Vec3::new(10.01, -0.5, 7.9)] {
            let (_, g) = n.value_grad(p);
            let fd = Vec3::new(
                n.value_grad(p + Vec3::X * e).0 - n.value_grad(p - Vec3::X * e).0,
                n.value_grad(p + Vec3::Y * e).0 - n.value_grad(p - Vec3::Y * e).0,
                n.value_grad(p + Vec3::Z * e).0 - n.value_grad(p - Vec3::Z * e).0,
            ) / (2.0 * e);
            assert!((g - fd).length() < 2e-2, "{g:?} vs {fd:?}");
        }
    }

    #[test]
    fn noise_is_continuous_bounded_and_seeded() {
        let a = Perlin::new(1);
        let b = Perlin::new(2);
        let mut differs = false;
        for i in 0..200 {
            let p = Vec3::new(i as f32 * 0.37, i as f32 * 0.11 - 3.0, i as f32 * 0.07);
            let (v, _) = a.value_grad(p);
            assert!(v.abs() <= 1.01, "{v}");
            assert!((a.value_grad(p + Vec3::splat(1e-4)).0 - v).abs() < 1e-2);
            differs |= (v - b.value_grad(p).0).abs() > 1e-3;
        }
        assert!(differs);
        assert_eq!(a.curl(Vec3::ONE), Perlin::new(1).curl(Vec3::ONE));
    }

    #[test]
    fn both_fields_are_divergence_free_and_comparable() {
        let (r, f) = (Field::Reference(Box::new(noise::Perlin::new(1))), Field::Fast(Box::new(Perlin::new(1))));
        let (mut lr, mut lf) = (0.0, 0.0);
        for i in 0..200 {
            let p = Vec3::new(i as f32 * 0.37, i as f32 * 0.11 - 3.0, i as f32 * 0.07);
            for fld in [&r, &f] {
                let e = 1e-2;
                let div = (fld.curl(p + Vec3::X * e).x - fld.curl(p - Vec3::X * e).x + fld.curl(p + Vec3::Y * e).y
                    - fld.curl(p - Vec3::Y * e).y
                    + fld.curl(p + Vec3::Z * e).z
                    - fld.curl(p - Vec3::Z * e).z)
                    / (2.0 * e);
                assert!(div.abs() < 0.5, "{div}");
            }
            lr += r.curl(p).length();
            lf += f.curl(p).length();
        }
        // same order of magnitude, so swapping fields does not change how strong the turbulence looks
        assert!((lr / lf).clamp(0.3, 3.0) == lr / lf, "{lr} vs {lf}");
    }

    #[test]
    fn periodic_and_stable_for_large_coordinates() {
        let n = Perlin::new(5);
        let p = Vec3::new(3.25, -7.5, 100.125);
        let (v, g) = n.value_grad(p);
        let (v2, g2) = n.value_grad(p + Vec3::new(256.0 * 1000.0, -256.0 * 40.0, 0.0));
        assert!((v - v2).abs() < 1e-4 && (g - g2).length() < 1e-3);
    }

    /// `cargo test --release -p we-particles -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_curl() {
        let n = Perlin::new(3);
        let t = std::time::Instant::now();
        let mut acc = Vec3::ZERO;
        for i in 0..1_000_000 {
            acc += n.curl(Vec3::new(i as f32 * 0.013, (i % 977) as f32 * 0.021, 0.5));
        }
        eprintln!("1M curls: {:?} (acc {acc:?})", t.elapsed());
        let t = std::time::Instant::now();
        let mut acc8 = Vec3::ZERO;
        for i in 0..125_000 {
            let pts: [Vec3; 8] = std::array::from_fn(|j| {
                let i = i * 8 + j;
                Vec3::new(i as f32 * 0.013, (i % 977) as f32 * 0.021, 0.5)
            });
            for c in n.curl8(&pts) {
                acc8 += c;
            }
        }
        eprintln!("1M curls, eight at a time: {:?} (acc {acc8:?})", t.elapsed());
    }
}
