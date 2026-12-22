//! Geometry of the `rope` particle renderer: the live particles, oldest first, are joined by a Catmull-Rom spline into
//! a ribbon of quads (port of upstream's `CParticle::renderRope`; the ribbon is widened in the vertex shader
//! `genericropeparticle`).

use glam::{Vec3, Vec4};
use std::collections::{HashMap, VecDeque};

/// Floats per vertex: pos+size(4), end+trail length(4), CP0+trail position(4), CP1+end size(4), end colour(4), uv(2),
/// start colour(4).
pub const ROPE_FLOATS: usize = 26;

pub struct RopeParams {
    pub subdivision: usize,
    pub uv_scale: f32,
    pub uv_scrolling: bool,
    pub uv_smoothing: bool,
    /// All particles live equally long (UV smoothing only applies then).
    pub uniform_lifetimes: bool,
    /// `ropetrail`: every particle is a ribbon of its own history instead of one point of a shared rope.
    pub trail: Option<TrailParams>,
}

/// History of a `ropetrail`: `segments` snapshots of each particle's position, one every `interval` seconds (the
/// renderer's `length` spread over the segments).
#[derive(Clone, Copy)]
pub struct TrailParams {
    pub segments: usize,
    pub interval: f32,
}

#[derive(Clone, Copy)]
pub struct RopePoint {
    pub pos: Vec3,
    pub size: f32,
    /// Colour and alpha.
    pub color: Vec4,
}

impl RopeParams {
    /// Sub-segments (quads) of a rope of `particles` particles.
    pub fn quads(&self, particles: usize) -> usize {
        match self.trail {
            Some(t) => particles * t.segments * self.subdivision.max(1),
            None => particles.saturating_sub(1) * self.subdivision.max(1),
        }
    }
}

/// The position histories of a `ropetrail`'s particles, by particle identity.
#[derive(Default)]
pub struct Trails {
    /// Time since the last snapshot.
    elapsed: f32,
    /// Newest snapshot first.
    hist: HashMap<u32, VecDeque<Vec3>>,
}

impl Trails {
    /// Move on by `dt` (one simulation step): when an interval is over, every live particle files its position (the
    /// oldest goes once there are `segments`), and particles that died lose their history. Returns how far the next
    /// snapshot is, 0..1 (the shader's `g_RenderVar0.z`: the newest segment is only that long).
    pub fn advance(&mut self, dt: f32, t: TrailParams, live: impl Iterator<Item = (u32, Vec3)>) -> f32 {
        self.elapsed += dt;
        // a long pause still files one snapshot, not a burst of identical ones
        if self.elapsed >= t.interval {
            self.elapsed %= t.interval;
            let mut seen = std::collections::HashSet::new();
            for (uid, pos) in live {
                seen.insert(uid);
                let h = self.hist.entry(uid).or_default();
                h.push_front(pos);
                h.truncate(t.segments);
            }
            self.hist.retain(|uid, _| seen.contains(uid));
        }
        (self.elapsed / t.interval).clamp(0.0, 1.0)
    }

    /// The points of a particle's ribbon: where it is now, then its snapshots from the newest back.
    pub fn points(&self, uid: u32, now: RopePoint, out: &mut Vec<RopePoint>) {
        out.clear();
        out.push(now);
        if let Some(h) = self.hist.get(&uid) {
            out.extend(h.iter().map(|&pos| RopePoint { pos, ..now }));
        }
    }
}

fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, t: f32) -> Vec3 {
    let (t2, t3) = (t * t, t * t * t);
    0.5 * (2.0 * p1 + (-p0 + p2) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2 + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

/// Write the quads of the rope into `out` (4 vertices of [`ROPE_FLOATS`] each per quad; the indices are fixed:
/// `0 1 2 2 3 0` per quad) and return how many quads there are. `out` must hold [`RopeParams::quads`] quads.
pub fn build(points: &[RopePoint], p: &RopeParams, time: f32, out: &mut [f32]) -> usize {
    if points.len() < 2 {
        return 0;
    }
    let sub = p.subdivision.max(1);
    let segments = points.len() - 1;
    let total = segments * sub + 1;
    // the spline: position, size and colour at every sub-point
    let mut pos = Vec::with_capacity(total);
    let mut size = Vec::with_capacity(total);
    let mut col = Vec::with_capacity(total);
    for i in 0..segments {
        let (p1, p2) = (points[i], points[i + 1]);
        let p0 = if i > 0 { points[i - 1] } else { p1 };
        let p3 = points.get(i + 2).copied().unwrap_or(p2);
        for k in 0..sub {
            let t = k as f32 / sub as f32;
            pos.push(catmull_rom(p0.pos, p1.pos, p2.pos, p3.pos, t));
            size.push(p1.size + (p2.size - p1.size) * t);
            col.push(p1.color.lerp(p2.color, t));
        }
    }
    let last = points[points.len() - 1];
    pos.push(last.pos);
    size.push(last.size);
    col.push(last.color);

    // The shader takes the texture's v from trailPosition / (trailLength - 1): count both in sub-segments. A UV scale
    // above one shortens the effective length, so the texture repeats.
    let quads = total - 1;
    let uv_scale = if p.uv_scale > 0.0 { p.uv_scale } else { 1.0 };
    let trail_length = quads as f32 / uv_scale + 1.0;
    let usable = trail_length - 1.0;

    let smoothing = p.uv_smoothing && p.uniform_lifetimes && !p.uv_scrolling;
    let mut arc = vec![0.0f32; if smoothing { total } else { 0 }];
    let mut arc_total = 0.0;
    if smoothing {
        for i in 1..total {
            arc_total += pos[i].distance(pos[i - 1]);
            arc[i] = arc_total;
        }
    }
    let scroll = if p.uv_scrolling && usable > 0.0 { (time % 10_000.0) * usable } else { 0.0 };

    for s in 0..quads {
        let (start, end) = (pos[s], pos[s + 1]);
        let prev = if s > 0 { pos[s - 1] } else { start };
        let after = pos.get(s + 2).copied().unwrap_or(end);
        let mut trail_position = if smoothing && arc_total > 0.0 { arc[s] / arc_total * quads as f32 } else { s as f32 };
        trail_position += scroll;
        for (corner, (ux, uy)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].into_iter().enumerate() {
            let v = &mut out[(s * 4 + corner) * ROPE_FLOATS..][..ROPE_FLOATS];
            v.copy_from_slice(&[
                start.x,
                start.y,
                start.z,
                size[s],
                end.x,
                end.y,
                end.z,
                trail_length,
                prev.x,
                prev.y,
                prev.z,
                trail_position,
                after.x,
                after.y,
                after.z,
                size[s + 1],
                col[s + 1].x,
                col[s + 1].y,
                col[s + 1].z,
                col[s + 1].w,
                ux,
                uy,
                col[s].x,
                col[s].y,
                col[s].z,
                col[s].w,
            ]);
        }
    }
    quads
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, size: f32) -> RopePoint {
        RopePoint { pos: Vec3::new(x, 0.0, 0.0), size, color: Vec4::new(1.0, 0.0, 0.0, 1.0) }
    }

    fn params() -> RopeParams {
        RopeParams { subdivision: 2, uv_scale: 1.0, uv_scrolling: false, uv_smoothing: false, uniform_lifetimes: false, trail: None }
    }

    #[test]
    fn a_rope_has_a_quad_per_sub_segment_and_carries_the_ends_in_every_vertex() {
        let pts = [pt(0.0, 10.0), pt(10.0, 20.0), pt(20.0, 40.0)];
        let p = params();
        assert_eq!(p.quads(3), 4);
        let mut out = vec![0.0; 4 * 4 * ROPE_FLOATS];
        assert_eq!(build(&pts, &p, 0.0, &mut out), 4);
        let v = |q: usize, c: usize| &out[(q * 4 + c) * ROPE_FLOATS..][..ROPE_FLOATS];
        // the first quad runs from the first particle to the spline's mid point (the first segment has no
        // predecessor, so it bends: 4.375 rather than 5)
        assert_eq!((v(0, 0)[0], v(0, 0)[3], v(0, 0)[4]), (0.0, 10.0, 4.375));
        // end size is halfway between 10 and 20
        assert_eq!(v(0, 0)[15], 15.0);
        // trail length counts the quads plus one; the position counts up from zero
        assert_eq!((v(0, 0)[7], v(0, 0)[11], v(3, 0)[11]), (5.0, 0.0, 3.0));
        // the corners carry the quad's uv, the same data otherwise
        assert_eq!([v(1, 0)[20], v(1, 0)[21]], [0.0, 0.0]);
        assert_eq!([v(1, 2)[20], v(1, 2)[21]], [1.0, 1.0]);
        assert_eq!(v(1, 0)[..20], v(1, 2)[..20]);
        // the last quad ends on the last particle
        assert_eq!((v(3, 0)[4], v(3, 0)[15]), (20.0, 40.0));
        // a rope needs two particles
        assert_eq!(build(&pts[..1], &p, 0.0, &mut out), 0);
    }

    #[test]
    fn trail_history_fills_up_and_forgets_the_dead() {
        let t = TrailParams { segments: 2, interval: 0.5 };
        let mut tr = Trails::default();
        let at = |x: f32| [(7u32, Vec3::new(x, 0.0, 0.0)), (8, Vec3::new(-x, 0.0, 0.0))];
        assert!((tr.advance(0.25, t, at(1.0).into_iter()) - 0.5).abs() < 1e-6);
        let mut pts = vec![];
        tr.points(7, pt(1.0, 5.0), &mut pts);
        assert_eq!(pts.len(), 1, "no snapshot yet");
        // an interval is over: one snapshot each; a second, third: the oldest goes
        assert!((tr.advance(0.25, t, at(2.0).into_iter())).abs() < 1e-6);
        tr.advance(0.5, t, at(3.0).into_iter());
        tr.advance(0.5, t, at(4.0).into_iter());
        tr.points(7, pt(5.0, 5.0), &mut pts);
        assert_eq!(pts.iter().map(|p| p.pos.x).collect::<Vec<_>>(), [5.0, 4.0, 3.0]);
        assert_eq!(pts[0].size, 5.0);
        // 8 died, 7 lives on
        tr.advance(0.5, t, [(7u32, Vec3::X)].into_iter());
        tr.points(8, pt(0.0, 1.0), &mut pts);
        assert_eq!(pts.len(), 1);
        // a long stall files one snapshot, not several
        tr.advance(10.0, t, [(7u32, Vec3::Y)].into_iter());
        tr.points(7, pt(0.0, 1.0), &mut pts);
        assert_eq!(pts[1].pos, Vec3::Y);
        assert_eq!(pts[2].pos, Vec3::X);
    }

    #[test]
    fn a_trail_rope_counts_its_quads_per_particle() {
        let p = RopeParams { trail: Some(TrailParams { segments: 4, interval: 0.25 }), subdivision: 1, ..params() };
        assert_eq!(p.quads(3), 12);
        // 5 points (now + 4 snapshots) make 4 quads whose trail length is quads + 1
        let pts: Vec<_> = (0..5).map(|i| pt(i as f32, 1.0)).collect();
        let mut out = vec![0.0; 4 * 4 * ROPE_FLOATS];
        assert_eq!(build(&pts, &p, 0.0, &mut out), 4);
        assert_eq!(out[7], 5.0);
    }

    #[test]
    fn uv_scale_shortens_the_trail_and_smoothing_follows_the_arc_length() {
        let pts = [pt(0.0, 1.0), pt(10.0, 1.0), pt(40.0, 1.0)];
        let mut out = vec![0.0; 4 * 4 * ROPE_FLOATS];
        let scaled = RopeParams { uv_scale: 2.0, ..params() };
        build(&pts, &scaled, 0.0, &mut out);
        assert_eq!(out[7], 4.0 / 2.0 + 1.0);
        let smooth = RopeParams { uv_smoothing: true, uniform_lifetimes: true, ..params() };
        build(&pts, &smooth, 0.0, &mut out);
        // the spline's first mid point is at x = 3.125 (non-uniform spacing bends it): 3.125 / 40 * 4 quads
        assert!((out[4 * ROPE_FLOATS + 11] - 0.3125).abs() < 1e-3, "{}", out[4 * ROPE_FLOATS + 11]);
        // scrolling moves it with time
        let scroll = RopeParams { uv_scrolling: true, ..params() };
        build(&pts, &scroll, 0.5, &mut out);
        assert!((out[11] - 0.5 * 4.0).abs() < 1e-3);
    }
}
