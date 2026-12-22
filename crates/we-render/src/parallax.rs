//! Camera parallax: the scene shifts a little with the pointer, each layer by its own depth.
//!
//! The offset follows upstream's formula (`(depth + amount) * displacement * scene width`, particles with a minimum
//! depth of 0.65), with one deliberate difference: `cameraparallaxdelay` is a smoothing time constant in seconds.
//! Upstream scales the blend factor by `delay * dt`, so a delay of 0 never moves and 0.1 takes ~10 s to settle.

use glam::{Mat4, Vec2, Vec3, Vec4};

pub(crate) const MIN_PARTICLE_DEPTH: f32 = 0.65;

pub(crate) struct Parallax {
    pub enabled: bool,
    pub amount: f32,
    pub influence: f32,
    pub delay: f32,
    /// Pointer in scene space, 0..1, y up. (0.5, 0.5) until a pointer shows up: no displacement.
    mouse: Vec2,
    disp: Vec2,
    last_time: Option<f32>,
    out: (u32, u32),
    /// Scene texture UV window shown by the output: (u0, u1, v_top, v_bottom).
    uv: [f32; 4],
    pub scene_width: f32,
}

impl Parallax {
    pub fn new(enabled: bool, amount: f32, influence: f32, delay: f32, scene_width: f32, out: (u32, u32)) -> Self {
        Self {
            enabled,
            amount,
            influence,
            delay,
            mouse: Vec2::splat(0.5),
            disp: Vec2::ZERO,
            last_time: None,
            out,
            uv: [0.0, 1.0, 0.0, 1.0],
            scene_width,
        }
    }

    pub fn set_output(&mut self, out: (u32, u32), uv: [f32; 4]) {
        self.out = out;
        self.uv = uv;
    }

    /// Pointer in output pixels (top-left origin), kept inside the scene.
    pub fn pointer(&mut self, x: f64, y: f64) {
        let (w, h) = (self.out.0.max(1) as f32, self.out.1.max(1) as f32);
        let u = self.uv[0] + (x as f32 / w).clamp(0.0, 1.0) * (self.uv[1] - self.uv[0]);
        let v = self.uv[2] + (y as f32 / h).clamp(0.0, 1.0) * (self.uv[3] - self.uv[2]);
        // a scene shown with bars (`fit`, or a very wide scene) maps the output edges beyond the scene: stop at its edge
        self.mouse = Vec2::new(u.clamp(0.0, 1.0), (1.0 - v).clamp(0.0, 1.0));
    }

    /// Advance the smoothed displacement to `time`.
    pub fn update(&mut self, time: f32) {
        if !self.enabled {
            return;
        }
        let target = (self.mouse - Vec2::splat(0.5)) * self.amount * self.influence;
        let dt = self.last_time.map_or(f32::INFINITY, |t| (time - t).max(0.0));
        self.last_time = Some(time);
        // the first update snaps (screenshots, a renderer rebuilt after a pause)
        let k = if self.delay <= 1e-3 || !dt.is_finite() { 1.0 } else { 1.0 - (-dt / self.delay).exp() };
        self.disp = self.disp.lerp(target, k.clamp(0.0, 1.0));
    }

    /// Scene-space translation for a layer of the given depth.
    pub fn offset(&self, depth: Vec2) -> Vec3 {
        if !self.enabled {
            return Vec3::ZERO;
        }
        Vec3::new((depth.x + self.amount) * self.disp.x * self.scene_width, (depth.y + self.amount) * self.disp.y * self.scene_width, 0.0)
    }

    /// Like [`Parallax::offset`], limited so that an image never uncovers an edge of the scene that it covered before
    /// moving. `quad` is the image's scene-space rectangle and `mvp` takes it to clip space. An image that exactly fills
    /// the scene along an axis therefore stays put along it, and one with a margin moves at most by that margin, so a
    /// pointer at the very top or bottom no longer shows the clear colour. Rotated images are left alone.
    pub fn offset_within_scene(&self, depth: Vec2, mvp: &Mat4, quad: &[[f32; 3]; 6]) -> Vec3 {
        let off = self.offset(depth);
        if off == Vec3::ZERO {
            return off;
        }
        let ndc = |p: [f32; 3]| {
            let c = *mvp * Vec4::new(p[0], p[1], p[2], 1.0);
            Vec2::new(c.x / c.w, c.y / c.w)
        };
        let corners: Vec<Vec2> = quad.iter().map(|p| ndc(*p)).collect();
        let (mut lo, mut hi) = (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY));
        for c in &corners {
            lo = lo.min(*c);
            hi = hi.max(*c);
        }
        // a rotated rectangle has corners that are neither on its left or right nor on its top or bottom edge
        let axis_aligned = corners
            .iter()
            .all(|c| ((c.x - lo.x).abs() < 1e-4 || (c.x - hi.x).abs() < 1e-4) && ((c.y - lo.y).abs() < 1e-4 || (c.y - hi.y).abs() < 1e-4));
        let (sx, sy) = (mvp.x_axis.x, mvp.y_axis.y);
        if !axis_aligned || sx.abs() < 1e-9 || sy.abs() < 1e-9 {
            return off;
        }
        // the shift in clip space, kept inside the room each covered edge has
        let limit = |shift: f32, lo: f32, hi: f32| {
            const EPS: f32 = 1e-4;
            let upper = if lo <= -1.0 + EPS { -1.0 - lo } else { f32::INFINITY };
            let lower = if hi >= 1.0 - EPS { 1.0 - hi } else { f32::NEG_INFINITY };
            shift.min(upper).max(lower)
        };
        Vec3::new(limit(off.x * sx, lo.x, hi.x) / sx, limit(off.y * sy, lo.y, hi.y) / sy, off.z)
    }

    /// Same for a particle system: shallow depths are pushed out to a minimum.
    pub fn particle_offset(&self, depth: Vec2) -> Vec3 {
        let d = |v: f32| if v.abs() < MIN_PARTICLE_DEPTH { MIN_PARTICLE_DEPTH.copysign(v) } else { v };
        self.offset(Vec2::new(d(depth.x), d(depth.y)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centred_pointer_means_no_displacement() {
        let mut p = Parallax::new(true, 0.5, 0.5, 0.1, 1920.0, (1920, 1080));
        p.update(0.0);
        assert_eq!(p.offset(Vec2::ONE), Vec3::ZERO);
    }

    #[test]
    fn pointer_moves_layers_by_depth_and_first_update_snaps() {
        let mut p = Parallax::new(true, 0.5, 1.0, 0.0, 1000.0, (100, 100));
        p.pointer(100.0, 0.0); // right, top: x +0.5, y up +0.5
        p.update(0.0);
        let o = p.offset(Vec2::new(1.0, 0.0));
        assert!((o.x - (1.0 + 0.5) * 0.25 * 1000.0).abs() < 1e-3, "{o:?}");
        assert!(o.y > 0.0);
        // particles never sit still
        assert!(p.particle_offset(Vec2::ZERO).x > 0.0);
    }

    #[test]
    fn delay_smooths_over_time_and_disabled_is_inert() {
        let mut p = Parallax::new(true, 1.0, 1.0, 1.0, 1000.0, (100, 100));
        p.update(0.0);
        p.pointer(100.0, 50.0);
        p.update(0.1);
        let part = p.disp.x;
        assert!(part > 0.0 && part < 0.5 * 0.2, "{part}");
        p.update(10.0);
        assert!((p.disp.x - 0.5).abs() < 1e-3);
        let off = Parallax::new(false, 1.0, 1.0, 0.0, 1000.0, (100, 100));
        assert_eq!(off.offset(Vec2::ONE), Vec3::ZERO);
    }

    #[test]
    fn an_image_never_uncovers_the_edge_it_covers() {
        // clip space equals scene space here: the scene spans -1..1 on both axes
        let mvp = Mat4::IDENTITY;
        let quad = |l: f32, b: f32, r: f32, t: f32| [[l, b, 0.0], [l, t, 0.0], [r, b, 0.0], [r, b, 0.0], [l, t, 0.0], [r, t, 0.0]];
        let mut p = Parallax::new(true, 1.0, 1.0, 0.0, 1.0, (100, 100));
        p.pointer(100.0, 0.0);
        p.update(0.0);
        let free = p.offset(Vec2::ZERO);
        assert!(free.x > 0.2 && free.y > 0.2, "{free:?}");
        // exactly the scene: no room on either axis
        assert_eq!(p.offset_within_scene(Vec2::ZERO, &mvp, &quad(-1.0, -1.0, 1.0, 1.0)), Vec3::new(0.0, 0.0, 0.0));
        // a 0.05 margin all round: at most that
        let o = p.offset_within_scene(Vec2::ZERO, &mvp, &quad(-1.05, -1.05, 1.05, 1.05));
        assert!((o.x - 0.05).abs() < 1e-5 && (o.y - 0.05).abs() < 1e-5, "{o:?}");
        // covers the left and right edges but is shorter than the scene: free to move up and down
        let o = p.offset_within_scene(Vec2::ZERO, &mvp, &quad(-1.0, -0.5, 1.0, 0.5));
        assert_eq!(o.y, free.y);
        assert_eq!(o.x, 0.0);
        // a small sprite in the middle moves freely
        assert_eq!(p.offset_within_scene(Vec2::ZERO, &mvp, &quad(-0.2, -0.2, 0.2, 0.2)), free);
    }

    #[test]
    fn a_pointer_over_the_bars_counts_as_the_scene_edge() {
        // a very wide scene on a 16:9 output is shown with its height squeezed: the output covers v -1..2
        let mut p = Parallax::new(true, 1.0, 1.0, 0.0, 1000.0, (100, 100));
        p.set_output((100, 100), [0.0, 1.0, -1.0, 2.0]);
        p.pointer(50.0, 0.0);
        assert_eq!(p.mouse, Vec2::new(0.5, 1.0));
        p.pointer(50.0, 100.0);
        assert_eq!(p.mouse, Vec2::new(0.5, 0.0));
        p.update(0.0);
        assert!(p.disp.y.abs() <= 0.5, "{:?}", p.disp);
    }

    #[test]
    fn uv_window_crops_the_pointer_mapping() {
        let mut p = Parallax::new(true, 1.0, 1.0, 0.0, 1000.0, (100, 100));
        p.set_output((100, 100), [0.25, 0.75, 0.0, 1.0]);
        p.pointer(0.0, 50.0);
        assert!((p.mouse.x - 0.25).abs() < 1e-6);
    }
}
