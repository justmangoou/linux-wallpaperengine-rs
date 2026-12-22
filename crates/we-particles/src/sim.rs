use crate::def::*;
use crate::perlin::Field;
use glam::{Vec2, Vec3};
use rand::rngs::SmallRng;
use rand::{RngExt, SeedableRng};
use std::f32::consts::{PI, TAU};
use std::time::Instant;

#[derive(Debug, Clone, Copy, Default)]
struct Osc1 {
    init: bool,
    freq: f32,
    scale: f32,
    phase: f32,
    base: f32,
}

#[derive(Debug, Clone, Copy, Default)]
struct Osc3 {
    init: bool,
    freq: Vec3,
    scale: Vec3,
    phase: Vec3,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Initial {
    pub color: Vec3,
    pub alpha: f32,
    pub size: f32,
    pub lifetime: f32,
}

/// One live particle.
#[derive(Debug, Clone, Copy)]
pub struct Particle {
    pub position: Vec3,
    pub velocity: Vec3,
    pub rotation: Vec3,
    pub angular_velocity: Vec3,
    pub color: Vec3,
    pub alpha: f32,
    pub size: f32,
    pub lifetime: f32,
    pub age: f32,
    /// Spritesheet frame (-1 = unassigned).
    pub frame: f32,
    pub initial: Initial,
    /// Stable identity (indices shift when dead particles are removed); lets child systems follow a parent particle.
    pub uid: u32,
}

impl Particle {
    /// 0..1 progress through the particle's life.
    pub fn life_pos(&self) -> f32 {
        if self.lifetime <= 0.0 {
            1.0
        } else {
            (self.age / self.lifetime).clamp(0.0, 1.0)
        }
    }
    pub fn alive(&self) -> bool {
        self.age < self.lifetime
    }
}

/// Per-instance multipliers from the scene object's `instanceoverride`.
#[derive(Debug, Clone, Copy)]
pub struct Overrides {
    pub alpha: f32,
    pub size: f32,
    pub lifetime: f32,
    pub speed: f32,
    pub rate: f32,
    pub count: f32,
    pub color: Vec3,
}

impl Default for Overrides {
    fn default() -> Self {
        Self { alpha: 1.0, size: 1.0, lifetime: 1.0, speed: 1.0, rate: 1.0, count: 1.0, color: Vec3::ONE }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ControlPoint {
    pub position: Vec3,
    pub offset: Vec3,
    pub link_mouse: bool,
    pub world_space: bool,
}

/// Which oscillator operators the system has; the state of the others is not kept at all.
#[derive(Debug, Clone, Copy)]
struct OscillatorsUsed {
    alpha: bool,
    size: bool,
    position: bool,
}

/// What a turbulence operator rolls once, when the system is created.
#[derive(Debug, Clone, Copy, Default)]
struct TurbulenceRoll {
    phase: f32,
    speed: f32,
}

#[derive(Default, Clone)]
struct EmitterState {
    timer: f32,
    delay: f32,
    duration_t: f32,
    instant_done: bool,
    periodic_t: f32,
    periodic_len: f32,
    periodic_wait: f32,
    emitting: bool,
}

/// What drives a child particle system (the parent's particles, not the child's own emitter timers).
/// Events carry the parent's time (since tracking began) at which they happened.
#[derive(Clone, Copy)]
pub enum Drive<'a> {
    /// Emit at these positions (a parent particle was born, or died) with the given probability each.
    Events(&'a [(f32, Vec3)], f32),
    /// Emit at a rate (per follower) at the current position of every live parent particle.
    Follow(&'a [Vec3]),
}

pub struct SpriteSheet {
    pub frames: u32,
    pub duration: f32,
}

/// The simulation state of one particle system. For a given seed it is deterministic.
pub struct System {
    pub def: Def,
    pub ov: Overrides,
    pub particles: Vec<Particle>,
    pub control_points: Vec<ControlPoint>,
    /// Object origin in scene-centred, y-up coordinates (used to place control points).
    pub origin: Vec3,
    pub screen: Vec2,
    pub sheet: Option<SpriteSheet>,
    max: usize,
    rng: SmallRng,
    noise: Field,
    estate: Vec<EmitterState>,
    // Oscillator state lives beside the particles (same indices), and only for the oscillators the system has: it is
    // ~80 bytes per particle that every other pass would otherwise stream through the cache.
    osc_alpha: Vec<Osc1>,
    osc_size: Vec<Osc1>,
    osc_pos: Vec<Osc3>,
    osc_on: OscillatorsUsed,
    next_uid: u32,
    /// Positions where particles were born / died since the last [`System::clear_events`], recorded only when a child
    /// system asks for them (`track_spawn` / `track_death`).
    pub spawned: Vec<(f32, Vec3)>,
    pub died: Vec<(f32, Vec3)>,
    track_spawn: bool,
    track_death: bool,
    track_epoch: f32,
    /// Child systems emit only through [`System::emit_external`], never from their own emitter timers.
    external: bool,
    anchor: Option<Vec3>,
    /// One entry per operator (only turbulence fills it in).
    turb: Vec<TurbulenceRoll>,
    time: f32,
}

fn debug_ops() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WE_DEBUG_OPS").is_some())
}

fn fade(t: f32, t0: f32, t1: f32, v0: f32, v1: f32) -> f32 {
    if t <= t0 {
        v0
    } else if t >= t1 || t1 <= t0 {
        v1
    } else {
        v0 + (v1 - v0) * (t - t0) / (t1 - t0)
    }
}

impl System {
    /// `origin` places the system in the scene (the object's scale is applied when drawing), `screen` is the scene size. The particle count is capped at 20 000.
    pub fn new(def: Def, ov: Overrides, origin: Vec3, screen: Vec2, sheet: Option<SpriteSheet>, seed: u64) -> Self {
        let mut rng = SmallRng::seed_from_u64(seed);
        let max = ((def.max_count as f32 * ov.count.max(0.0)).round() as usize).clamp(0, 20_000);
        let estate = def.emitters.iter().map(|e| EmitterState { delay: e.delay, ..Default::default() }).collect();
        let turb = def
            .operators
            .iter()
            .map(|o| match o {
                Operator::Turbulence { speed_min, speed_max, phase_min, phase_max, .. } => TurbulenceRoll {
                    phase: rand_range(&mut rng, *phase_min, *phase_max),
                    speed: rand_range(&mut rng, *speed_min, *speed_max),
                },
                _ => TurbulenceRoll::default(),
            })
            .collect();
        let mut control_points = vec![ControlPoint::default(); 8];
        for cp in &def.control_points {
            if (0..8).contains(&cp.id) {
                let c = &mut control_points[cp.id as usize];
                // offsets are authored y-down like every other vector
                c.offset = Vec3::new(cp.offset.x, -cp.offset.y, cp.offset.z);
                c.link_mouse = cp.flags & 1 != 0;
                c.world_space = cp.flags & 2 != 0;
                if !c.link_mouse {
                    c.position = if c.world_space { c.offset - origin } else { c.offset };
                }
            }
        }
        let has = |f: fn(&Operator) -> bool| def.operators.iter().any(f);
        let osc_on = OscillatorsUsed {
            alpha: has(|o| matches!(o, Operator::OscillateAlpha(_))),
            size: has(|o| matches!(o, Operator::OscillateSize(_))),
            position: has(|o| matches!(o, Operator::OscillatePosition(_))),
        };
        let mut s = Self {
            def,
            ov,
            particles: Vec::with_capacity(max),
            control_points,
            origin,
            screen,
            sheet,
            max,
            rng,
            noise: Field::new(seed),
            estate,
            osc_alpha: vec![],
            osc_size: vec![],
            osc_pos: vec![],
            osc_on,
            next_uid: 0,
            spawned: vec![],
            died: vec![],
            track_spawn: false,
            track_death: false,
            track_epoch: 0.0,
            external: false,
            anchor: None,
            turb,
            time: 0.0,
        };
        // pre-warm: the system starts as if it had already been running for `starttime`
        let warm = s.def.start_time.clamp(0.0, 30.0);
        let step = 1.0 / 30.0;
        let mut t = 0.0;
        while t < warm {
            s.update(step, None);
            t += step;
        }
        s
    }

    /// A child system: same as [`System::new`] but without pre-warm, and driven by its parent's particles.
    pub fn new_child(mut def: Def, ov: Overrides, origin: Vec3, screen: Vec2, sheet: Option<SpriteSheet>, seed: u64) -> Self {
        def.start_time = 0.0;
        let mut s = Self::new(def, ov, origin, screen, sheet, seed);
        s.external = true;
        s
    }

    /// Start recording birth / death positions for child systems (times are relative to now).
    pub fn track_events(&mut self, spawn: bool, death: bool) {
        if !(self.track_spawn || self.track_death) {
            self.track_epoch = self.time;
        }
        self.track_spawn |= spawn;
        self.track_death |= death;
    }

    pub fn clear_events(&mut self) {
        self.spawned.clear();
        self.died.clear();
    }

    /// Positions of the live particles (for children that follow them).
    pub fn positions(&self) -> Vec<Vec3> {
        self.particles.iter().filter(|p| p.alive() && p.position.is_finite()).map(|p| p.position).collect()
    }

    /// Emit particles for a child system from its parent's events / particles (call before [`System::update`]).
    pub fn emit_external(&mut self, drive: Drive, dt: f32) {
        let emitters = std::mem::take(&mut self.def.emitters);
        match drive {
            Drive::Events(at, probability) => {
                let (t0, t1) = (self.time, self.time + dt + 1e-4);
                for &(_, a) in at.iter().filter(|(t, _)| *t > t0 && *t <= t1) {
                    for e in &emitters {
                        if probability < 1.0 && self.rng.random::<f32>() >= probability {
                            continue;
                        }
                        // the emitter's rate is the number of particles per event
                        for _ in 0..(e.rate * self.ov.rate).round().max(1.0) as u32 {
                            self.push_at(e, a);
                        }
                    }
                }
            }
            Drive::Follow(at) if !at.is_empty() => {
                for (ei, e) in emitters.iter().enumerate() {
                    let st = &mut self.estate[ei];
                    st.timer += dt * e.rate * self.ov.rate * at.len() as f32;
                    let n = st.timer as u32;
                    st.timer -= n as f32;
                    for i in 0..n as usize {
                        self.push_at(e, at[(self.next_uid as usize + i) % at.len()]);
                    }
                }
            }
            Drive::Follow(_) => {}
        }
        self.def.emitters = emitters;
    }

    fn push_at(&mut self, e: &Emitter, anchor: Vec3) {
        if self.particles.len() >= self.max {
            return;
        }
        self.anchor = Some(anchor);
        let p = self.spawn(e);
        self.push_particle(p);
    }

    fn push_particle(&mut self, mut p: Particle) {
        p.uid = self.next_uid;
        self.next_uid = self.next_uid.wrapping_add(1);
        if self.track_spawn {
            self.spawned.push((self.time - self.track_epoch, p.position));
        }
        self.particles.push(p);
        if self.osc_on.alpha {
            self.osc_alpha.push(Osc1::default());
        }
        if self.osc_on.size {
            self.osc_size.push(Osc1::default());
        }
        if self.osc_on.position {
            self.osc_pos.push(Osc3::default());
        }
    }

    /// Advance the system by `dt` seconds (at most 0.1). `mouse` is the pointer position normalised to 0..1 (top-left
    /// origin), if known; it moves the control points that follow the mouse.
    pub fn update(&mut self, dt: f32, mouse: Option<Vec2>) {
        let dt = dt.min(0.1);
        if dt <= 0.0 {
            return;
        }
        self.time += dt;
        if let Some(m) = mouse {
            for cp in &mut self.control_points {
                if cp.link_mouse {
                    let p = Vec3::new(m.x * self.screen.x - self.screen.x / 2.0, self.screen.y / 2.0 - m.y * self.screen.y, 0.0);
                    cp.position = p + cp.offset - self.origin;
                }
            }
        }
        let tdbg = debug_ops().then(Instant::now);
        if !self.external {
            let emitters = std::mem::take(&mut self.def.emitters);
            for (i, e) in emitters.iter().enumerate() {
                self.emit(i, e, dt);
            }
            self.def.emitters = emitters;
        }
        if let Some(t) = tdbg {
            eprintln!("emit {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
        }
        for p in &mut self.particles {
            p.age += dt;
        }
        let ops = std::mem::take(&mut self.def.operators);
        for (oi, op) in ops.iter().enumerate() {
            let t0 = debug_ops().then(Instant::now);
            self.operate(oi, op, dt);
            if let Some(t) = t0 {
                eprintln!(
                    "op {oi} {:?} {:.3} ms ({} live)",
                    std::mem::discriminant(op),
                    t.elapsed().as_secs_f64() * 1e3,
                    self.particles.len()
                );
            }
        }
        self.def.operators = ops;
        // spritesheet animation
        if let Some(sheet) = &self.sheet {
            let frames = sheet.frames as f32;
            let seq = if self.def.sequence_multiplier > 0.0 { self.def.sequence_multiplier } else { 1.0 };
            let randomframe = self.def.animation_mode == "randomframe";
            let once = self.def.animation_mode == "once";
            for p in &mut self.particles {
                let lp = p.life_pos();
                if randomframe {
                    if p.frame < 0.0 {
                        p.frame = self.rng.random_range(0..sheet.frames.max(1)) as f32;
                    }
                } else if once {
                    p.frame = (lp * frames * seq).min(frames - 1.0);
                } else if sheet.duration > 0.0 {
                    let cycle = (p.age * seq) % sheet.duration / sheet.duration;
                    p.frame = (cycle * frames) % frames;
                } else {
                    p.frame = (lp * frames * seq) % frames;
                }
            }
        }
        let tr = debug_ops().then(Instant::now);
        self.compact();
        if let Some(t) = tr {
            eprintln!("retain+sheet {:.3} ms", t.elapsed().as_secs_f64() * 1e3);
        }
    }

    /// Port of upstream's vortex operator (`dt` already includes the instance's speed override). Our particle space is
    /// upstream's with y mirrored (see the emitters), so the offset and axis get their y negated and the spin direction
    /// (a cross product, which a mirror reverses) is flipped to keep the rotation the same on screen.
    fn vortex(&mut self, v: &Vortex, dt: f32) {
        // with audio the operator needs an amplitude, which nothing provides (upstream's `TODO` as well)
        if v.audio_mode > 0 {
            return;
        }
        let offset = Vec3::new(v.offset.x, -v.offset.y, v.offset.z);
        let center = match self.control_points.get(v.control_point.max(0) as usize).filter(|_| v.control_point >= 0) {
            Some(cp) => cp.position + offset,
            None => offset,
        };
        let axis = Vec3::new(v.axis.x, -v.axis.y, v.axis.z);
        let axis = if axis.length() > 0.0 { axis.normalize() } else { Vec3::Z };
        let (infinite, maintain, ring) = (v.flags & 1 != 0, v.flags & 2 != 0, v.flags & 4 != 0);
        for p in &mut self.particles {
            let to = p.position - center;
            let radial = if infinite { to - axis * to.dot(axis) } else { to };
            let distance = radial.length();
            let tangent = -axis.cross(radial);
            if tangent.length() <= 0.001 {
                continue; // on the axis
            }
            let tangent = tangent.normalize();
            let mut speed = 0.0;
            let mut radial_force = Vec3::ZERO;
            if ring {
                let inner = v.ring_radius - v.ring_width * 0.5;
                let outer = v.ring_radius + v.ring_width * 0.5;
                if distance < inner {
                    // the hollow middle: no spin
                } else if distance <= outer {
                    speed = mix(v.speed_inner, v.speed_outer, (distance - inner) / v.ring_width);
                } else if distance <= outer + v.ring_pull_distance {
                    let pull = (distance - outer) / v.ring_pull_distance;
                    speed = v.speed_outer * (1.0 - pull);
                    if distance > 0.001 {
                        radial_force = -radial.normalize() * v.ring_pull_force * pull;
                    }
                }
            } else {
                let mid = v.distance_outer - v.distance_inner + 0.1;
                speed = if mid < 0.0 || distance < v.distance_inner {
                    v.speed_inner
                } else if distance > v.distance_outer {
                    v.speed_outer
                } else {
                    mix(v.speed_inner, v.speed_outer, (distance - v.distance_inner) / mid)
                };
            }
            p.velocity += tangent * speed * dt + radial_force * dt;
            if maintain && distance > 0.001 {
                p.velocity += -radial.normalize() * v.center_force * dt;
            }
        }
    }

    /// Drop dead particles (keeping order) together with their oscillator state.
    fn compact(&mut self) {
        let mut w = 0;
        for r in 0..self.particles.len() {
            if !self.particles[r].alive() {
                if self.track_death {
                    self.died.push((self.time - self.track_epoch, self.particles[r].position));
                }
                continue;
            }
            if w != r {
                self.particles[w] = self.particles[r];
                if self.osc_on.alpha {
                    self.osc_alpha[w] = self.osc_alpha[r];
                }
                if self.osc_on.size {
                    self.osc_size[w] = self.osc_size[r];
                }
                if self.osc_on.position {
                    self.osc_pos[w] = self.osc_pos[r];
                }
            }
            w += 1;
        }
        self.particles.truncate(w);
        self.osc_alpha.truncate(if self.osc_on.alpha { w } else { 0 });
        self.osc_size.truncate(if self.osc_on.size { w } else { 0 });
        self.osc_pos.truncate(if self.osc_on.position { w } else { 0 });
    }

    fn emit(&mut self, ei: usize, e: &Emitter, dt: f32) {
        let st = &mut self.estate[ei];
        if self.particles.len() >= self.max {
            return;
        }
        if st.delay > 0.0 {
            st.delay -= dt;
            return;
        }
        if e.duration > 0.0 {
            st.duration_t += dt;
            if st.duration_t >= e.duration {
                return;
            }
        }
        if e.flags & 4 != 0 {
            st.periodic_t += dt;
            if !st.emitting {
                if st.periodic_t >= st.periodic_wait {
                    st.emitting = true;
                    st.periodic_t = 0.0;
                    st.periodic_len = rand_range(&mut self.rng, e.periodic_duration.0, e.periodic_duration.1);
                } else {
                    return;
                }
            } else if st.periodic_t >= st.periodic_len {
                st.emitting = false;
                st.periodic_t = 0.0;
                st.periodic_wait = rand_range(&mut self.rng, e.periodic_delay.0, e.periodic_delay.1);
                return;
            }
        }
        let mut to_emit = 0u32;
        if e.instantaneous > 0 && !st.instant_done {
            to_emit = (e.instantaneous as f32 * self.ov.count).round() as u32;
            st.instant_done = true;
        }
        if e.rate > 0.0 {
            st.timer += dt * e.rate * self.ov.rate;
            let n = st.timer as u32;
            st.timer -= n as f32;
            to_emit += if e.flags & 2 != 0 { n.min(1) } else { n };
        }
        for _ in 0..to_emit {
            if self.particles.len() >= self.max {
                break;
            }
            let p = self.spawn(e);
            self.push_particle(p);
        }
    }

    fn spawn(&mut self, e: &Emitter) -> Particle {
        let anchor = self.anchor.take();
        let mut origin = Vec3::new(e.origin.x, -e.origin.y, e.origin.z);
        if e.control_point >= 0 && (e.control_point as usize) < self.control_points.len() {
            origin += self.control_points[e.control_point as usize].position;
        }
        let mut velocity = Vec3::ZERO;
        let pos = match e.kind {
            EmitterKind::Box => {
                let mut r = Vec3::ZERO;
                for a in 0..3 {
                    let mut d = rand_range(&mut self.rng, e.distance_min[a], e.distance_max[a]);
                    if self.rng.random::<f32>() < 0.5 {
                        d = -d;
                    }
                    r[a] = d;
                }
                r * Vec3::new(e.directions.x, -e.directions.y, e.directions.z)
            }
            EmitterKind::Sphere => {
                let (mn, mx) = (e.distance_min.x, e.distance_max.x);
                let perspective = self.def.flags & 4 != 0;
                let mut r = if !perspective {
                    let ang = self.rng.random_range(0.0..TAU);
                    let rad = rand_range(&mut self.rng, mn * mn, mx * mx).sqrt();
                    Vec3::new(rad * ang.cos(), rad * ang.sin(), rand_range(&mut self.rng, -mx, mx))
                } else {
                    let th = self.rng.random_range(0.0..TAU);
                    let ct: f32 = self.rng.random_range(-1.0..=1.0);
                    let st = (1.0 - ct * ct).sqrt();
                    let rad = rand_range(&mut self.rng, mn.powi(3), mx.powi(3)).cbrt();
                    Vec3::new(st * th.cos(), st * th.sin(), ct) * rad
                };
                r *= e.directions;
                for a in 0..3 {
                    match e.sign[a] {
                        1 => r[a] = r[a].abs(),
                        -1 => r[a] = -r[a].abs(),
                        _ => {}
                    }
                }
                if e.speed_max > 0.0 || e.speed_min != 0.0 {
                    let dir = if r.length() > 0.0 { r.normalize() } else { Vec3::Y };
                    velocity = dir * rand_range(&mut self.rng, e.speed_min, e.speed_max);
                }
                // authored y-down
                Vec3::new(r.x, -r.y, r.z)
            }
        };
        let ov = self.ov;
        let mut p = Particle {
            position: match anchor {
                Some(a) => a + pos,
                None => origin + pos,
            },
            velocity,
            rotation: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            color: ov.color,
            alpha: ov.alpha,
            size: 20.0 * ov.size,
            lifetime: ov.lifetime,
            age: 0.0,
            frame: -1.0,
            initial: Initial::default(),
            uid: 0,
        };
        p.initial = Initial { color: p.color, alpha: p.alpha, size: p.size, lifetime: p.lifetime };
        let inits = std::mem::take(&mut self.def.initializers);
        for init in &inits {
            self.initialize(init, &mut p);
        }
        self.def.initializers = inits;
        p
    }

    fn initialize(&mut self, init: &Initializer, p: &mut Particle) {
        let ov = self.ov;
        match init {
            Initializer::LifetimeRandom { min, max } => {
                p.lifetime = rand_range(&mut self.rng, *min, *max) * ov.lifetime;
                p.initial.lifetime = p.lifetime;
            }
            Initializer::SizeRandom { min, max, exponent } => {
                let t: f32 = self.rng.random::<f32>().powf(*exponent);
                p.size = (min + t * (max - min)) * ov.size / 2.0;
                p.initial.size = p.size;
            }
            Initializer::AlphaRandom { min, max } => {
                p.alpha = rand_range(&mut self.rng, *min, *max) * ov.alpha;
                p.initial.alpha = p.alpha;
            }
            Initializer::ColorRandom { min, max } => {
                p.color = rand_vec(&mut self.rng, *min, *max) * ov.color;
                p.initial.color = p.color;
            }
            Initializer::VelocityRandom { min, max } => {
                let mut v = rand_vec(&mut self.rng, *min, *max) * ov.speed;
                v.y = -v.y;
                p.velocity += v;
            }
            Initializer::RotationRandom { min, max } => {
                p.rotation = rand_vec(&mut self.rng, *min, *max) * ov.speed;
            }
            Initializer::AngularVelocityRandom { min, max, exponent } => {
                let mut r = Vec3::ZERO;
                for a in 0..3 {
                    let t: f32 = self.rng.random::<f32>().powf(*exponent);
                    r[a] = min[a] + t * (max[a] - min[a]);
                }
                p.angular_velocity = r * ov.speed;
            }
            Initializer::TurbulentVelocityRandom {
                speed_min,
                speed_max,
                offset,
                scale,
                time_scale,
                phase_min,
                phase_max,
                forward,
                right,
            } => {
                // direction from curl noise sampled at the spawn point, perpendicular spread via `right`
                let phase = rand_range(&mut self.rng, *phase_min, *phase_max);
                let samp = p.position * *scale * 0.01 + Vec3::splat(phase + self.time * *time_scale);
                let c = self.noise.curl(samp);
                let mut dir = if c.length() > 1e-4 { c.normalize() } else { *forward };
                dir = (dir + *right * (*offset * 0.01)).normalize_or_zero();
                let speed = rand_range(&mut self.rng, *speed_min, *speed_max);
                let mut v = dir * speed * ov.speed;
                v.y = -v.y;
                p.velocity += v;
            }
        }
    }

    fn operate(&mut self, oi: usize, op: &Operator, dt: f32) {
        let ov = self.ov;
        let time = self.time;
        match *op {
            Operator::Movement { drag, gravity } => {
                let g = Vec3::new(gravity.x, -gravity.y, gravity.z);
                let df = (1.0 - drag * dt).max(0.0);
                for p in &mut self.particles {
                    p.position += p.velocity * dt;
                    p.velocity += g * dt * ov.speed;
                    p.velocity *= df;
                }
            }
            Operator::AngularMovement { drag, force } => {
                let df = (1.0 - drag * dt).max(0.0);
                for p in &mut self.particles {
                    p.rotation += p.angular_velocity * dt * ov.speed;
                    p.angular_velocity += force * dt * ov.speed;
                    p.angular_velocity *= df;
                    for a in 0..3 {
                        while p.rotation[a] > PI {
                            p.rotation[a] -= TAU;
                        }
                        while p.rotation[a] < -PI {
                            p.rotation[a] += TAU;
                        }
                    }
                }
            }
            Operator::AlphaFade { fade_in, fade_out } => {
                for (i, p) in self.particles.iter_mut().enumerate() {
                    let life = p.life_pos();
                    let m = if life <= fade_in {
                        fade(life, 0.0, fade_in, 0.0, 1.0)
                    } else if life > fade_out {
                        1.0 - fade(life, fade_out, 1.0, 0.0, 1.0)
                    } else {
                        1.0
                    };
                    p.alpha = p.initial.alpha * m;
                    if let Some(o) = self.osc_alpha.get_mut(i) {
                        o.base = p.alpha;
                    }
                }
            }
            Operator::SizeChange { start_time, end_time, start, end } => {
                for (i, p) in self.particles.iter_mut().enumerate() {
                    p.size = p.initial.size * fade(p.life_pos(), start_time, end_time, start, end);
                    if let Some(o) = self.osc_size.get_mut(i) {
                        o.base = p.size;
                    }
                }
            }
            Operator::AlphaChange { start_time, end_time, start, end } => {
                for (i, p) in self.particles.iter_mut().enumerate() {
                    p.alpha = p.initial.alpha * fade(p.life_pos(), start_time, end_time, start, end);
                    if let Some(o) = self.osc_alpha.get_mut(i) {
                        o.base = p.alpha;
                    }
                }
            }
            Operator::ColorChange { start_time, end_time, start, end } => {
                for p in &mut self.particles {
                    let l = p.life_pos();
                    let c = Vec3::new(
                        fade(l, start_time, end_time, start.x, end.x),
                        fade(l, start_time, end_time, start.y, end.y),
                        fade(l, start_time, end_time, start.z, end.z),
                    );
                    p.color = p.initial.color * c;
                }
            }
            Operator::Turbulence { scale, time_scale, mask, .. } => {
                let TurbulenceRoll { phase, speed } = self.turb[oi];
                if speed <= 1e-4 {
                    return;
                }
                let ns = scale * 2.0;
                // eight particles per noise evaluation (the fast field does them together; the results are the same)
                for chunk in self.particles.chunks_mut(8) {
                    let mut at = [Vec3::ZERO; 8];
                    for (a, p) in at.iter_mut().zip(chunk.iter()) {
                        let mut np = p.position;
                        np.x += phase + time_scale * time;
                        np *= ns;
                        *a = np;
                    }
                    let curls = self.noise.curl8(&at);
                    for (p, mut c) in chunk.iter_mut().zip(curls) {
                        let len = c.length();
                        if len > 1e-4 {
                            c = c / len * speed;
                        }
                        p.velocity += c * mask * dt * ov.speed;
                    }
                }
            }
            Operator::ControlPointAttract { control_point, origin, scale, threshold } => {
                let Some(cp) = self.control_points.get(control_point.max(0) as usize) else { return };
                let center = cp.position + Vec3::new(origin.x, -origin.y, origin.z);
                let th = threshold / 2.0;
                for p in &mut self.particles {
                    let to = center - p.position;
                    let d = to.length();
                    if d > 0.001 && d < th {
                        p.velocity += to / d * scale * dt * ov.speed;
                    }
                }
            }
            Operator::Vortex(ref v) => self.vortex(v, dt * ov.speed),
            Operator::OscillateAlpha(ref o) => oscillate(&mut self.rng, o, &mut self.particles, &mut self.osc_alpha, |p| &mut p.alpha),
            Operator::OscillateSize(ref o) => oscillate(&mut self.rng, o, &mut self.particles, &mut self.osc_size, |p| &mut p.size),
            Operator::OscillatePosition(ref o) => {
                // An axis with a zero mask adds nothing to the position, so its sine is never computed (the random
                // numbers are still drawn for every axis to keep the stream the same).
                let active = [o.mask[0] != 0.0, o.mask[1] != 0.0, o.mask[2] != 0.0];
                for (p, st) in self.particles.iter_mut().zip(self.osc_pos.iter_mut()) {
                    if !st.init {
                        for a in 0..3 {
                            st.freq[a] = rand_range(&mut self.rng, o.freq.0, o.freq.1);
                            st.scale[a] = rand_range(&mut self.rng, o.scale.0, o.scale.1);
                            st.phase[a] = rand_range(&mut self.rng, o.phase.0, o.phase.1 + TAU);
                        }
                        st.init = true;
                    }
                    let mut d = Vec3::ZERO;
                    for a in (0..3).filter(|&a| active[a]) {
                        let w = st.freq[a];
                        d[a] = -st.scale[a] * w * (w * p.age + st.phase[a]).sin() * dt * o.mask[a] * ov.speed;
                    }
                    p.position += d;
                }
            }
        }
    }
}

/// Oscillates the value `field` selects, around the `base` that the fade operators keep up to date.
fn oscillate(rng: &mut SmallRng, o: &Oscillate, particles: &mut [Particle], states: &mut [Osc1], field: fn(&mut Particle) -> &mut f32) {
    for (p, s) in particles.iter_mut().zip(states) {
        let age = p.age;
        let value = field(p);
        if !s.init {
            s.freq = rand_range(rng, o.freq.0, o.freq.1);
            s.scale = rand_range(rng, o.scale.0, o.scale.1);
            s.phase = rand_range(rng, o.phase.0, o.phase.1 + TAU);
            s.base = *value;
            s.init = true;
        }
        *value = s.base * mix(o.scale.0, o.scale.1, ((s.freq * age + s.phase).cos() + 1.0) * 0.5);
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn rand_range(rng: &mut SmallRng, a: f32, b: f32) -> f32 {
    if (b - a).abs() < f32::EPSILON {
        a
    } else if a < b {
        rng.random_range(a..b)
    } else {
        rng.random_range(b..a)
    }
}

fn rand_vec(rng: &mut SmallRng, a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(rand_range(rng, a.x, b.x), rand_range(rng, a.y, b.y), rand_range(rng, a.z, b.z))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(json: &str) -> Def {
        parse(&serde_json::from_str(json).unwrap()).unwrap()
    }

    const EX: &str = r#"{"material":"m","maxcount":500,"starttime":0,
      "emitter":[{"name":"sphererandom","rate":20,"origin":"0 0 0","directions":"1 1 0","distancemin":32,"distancemax":512}],
      "initializer":[{"name":"lifetimerandom","min":3,"max":5},{"name":"sizerandom","min":50,"max":200},
        {"name":"velocityrandom","min":"-50 -50 0","max":"50 50 0"},{"name":"colorrandom","min":"255 255 255","max":"255 255 255"}],
      "operator":[{"name":"movement","gravity":"0 0 0"},{"name":"alphafade","fadeintime":0.5}]}"#;

    #[test]
    fn emits_at_rate_and_dies() {
        let mut s = System::new(def(EX), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 1);
        for _ in 0..60 {
            s.update(1.0 / 60.0, None);
        }
        // ~20/s for 1s
        assert!((15..=25).contains(&s.particles.len()), "{}", s.particles.len());
        for _ in 0..600 {
            s.update(1.0 / 60.0, None);
        }
        // steady state ≈ rate × mean lifetime (4s) = 80
        assert!((50..=110).contains(&s.particles.len()), "{}", s.particles.len());
        assert!(s.particles.iter().all(|p| p.alpha >= 0.0 && p.size > 0.0));
    }

    /// A system without emitters whose only operator is the given vortex, and one particle at `at`.
    fn vortex_at(op: &str, at: Vec3) -> System {
        let j = format!(r#"{{"material":"m","maxcount":10,"operator":[{op}]}}"#);
        let mut s = System::new(def(&j), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 1);
        s.particles = vec![Particle { position: at, ..test_particle() }];
        s
    }

    fn test_particle() -> Particle {
        Particle {
            position: Vec3::ZERO,
            velocity: Vec3::ZERO,
            rotation: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            color: Vec3::ONE,
            alpha: 1.0,
            size: 1.0,
            lifetime: 100.0,
            age: 0.0,
            frame: -1.0,
            initial: Initial::default(),
            uid: 0,
        }
    }

    fn spin(op: &str, at: Vec3) -> Vec3 {
        let mut s = vortex_at(op, at);
        s.update(0.01, None);
        s.particles[0].velocity
    }

    #[test]
    fn oscillating_position_follows_the_mask() {
        // each particle rolls its own frequency, scale and phase; the step is -scale * w * sin(w * age + phase) * dt
        // on the axes the mask lets through, and the masked-out axis does not move at all
        let op = r#"{"name":"oscillateposition","frequencymin":1,"frequencymax":4,"scalemin":2,"scalemax":5,"mask":"1 0.5 0"}"#;
        let mut s = vortex_at(op, Vec3::ZERO);
        s.osc_pos = vec![Osc3::default()];
        let dt = 0.01;
        s.update(dt, None);
        let (age, st) = (s.particles[0].age, s.osc_pos[0]);
        let step = |a: usize, m: f32| -st.scale[a] * st.freq[a] * (st.freq[a] * age + st.phase[a]).sin() * dt * m;
        let p = s.particles[0].position;
        assert!((p.x - step(0, 1.0)).abs() < 1e-6 && (p.y - step(1, 0.5)).abs() < 1e-6, "{p:?}");
        assert_ne!(p.x, 0.0);
        assert_eq!(p.z, 0.0);
    }

    #[test]
    fn vortex_spins_counter_clockwise_on_screen_and_by_distance() {
        // standard mode: inside `distanceinner` the full inner speed; our y points down, so a particle right of the
        // centre (screen +x) is pushed to screen-up, which is -y here
        let op = r#"{"name":"vortex","distanceinner":100,"distanceouter":200,"speedinner":1000,"speedouter":0,"axis":"0 0 1"}"#;
        let v = spin(op, Vec3::new(50.0, 0.0, 0.0));
        assert!(v.x.abs() < 1e-3 && (v.y + 10.0).abs() < 1e-3 && v.z.abs() < 1e-3, "{v:?}");
        // half way between the radii the speed is mixed, beyond the outer radius it is the outer speed
        let mid = spin(op, Vec3::new(150.0, 0.0, 0.0));
        assert!((mid.y + 5.0).abs() < 0.1, "{mid:?}");
        assert!(spin(op, Vec3::new(300.0, 0.0, 0.0)).length() < 1e-3);
        // on the axis nothing happens
        assert_eq!(spin(op, Vec3::ZERO), Vec3::ZERO);
    }

    #[test]
    fn vortex_flags_ring_and_centre_force() {
        // ring: no spin in the hollow middle, full spin on the ring, a pull towards it from outside
        let ring = r#"{"name":"vortex","flags":4,"ringradius":100,"ringwidth":20,"speedinner":1000,"speedouter":1000,"ringpulldistance":50,"ringpullforce":100}"#;
        assert_eq!(spin(ring, Vec3::new(50.0, 0.0, 0.0)), Vec3::ZERO);
        assert!((spin(ring, Vec3::new(100.0, 0.0, 0.0)).y + 10.0).abs() < 1e-3);
        let pulled = spin(ring, Vec3::new(135.0, 0.0, 0.0));
        assert!(pulled.x < 0.0, "pulled towards the ring: {pulled:?}");
        // maintain distance: a pull to the centre
        let keep = r#"{"name":"vortex","flags":2,"speedinner":0,"centerforce":300}"#;
        assert!((spin(keep, Vec3::new(10.0, 0.0, 0.0)).x + 3.0).abs() < 1e-3);
        // with audio processing on and no audio, upstream skips the operator
        let audio = r#"{"name":"vortex","audioprocessingmode":1}"#;
        assert_eq!(spin(audio, Vec3::new(10.0, 0.0, 0.0)), Vec3::ZERO);
    }

    fn child(rate: f32) -> System {
        let j = EX
            .replace("\"rate\":20", &format!("\"rate\":{rate}"))
            .replace("\"distancemax\":512", "\"distancemax\":0")
            .replace("\"distancemin\":32", "\"distancemin\":0");
        System::new_child(def(&j), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 3)
    }

    #[test]
    fn parent_records_births_and_deaths_for_children() {
        let mut p = System::new(def(EX), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 1);
        p.track_events(true, true);
        for _ in 0..300 {
            p.update(1.0 / 60.0, None);
        }
        // ~20 births per second for 5 s, lifetimes are 3-5 s so some have died
        assert!((80..120).contains(&p.spawned.len()), "{}", p.spawned.len());
        assert!(!p.died.is_empty());
        assert!(p.spawned.windows(2).all(|w| w[0].0 <= w[1].0), "events are in time order");
        p.clear_events();
        assert!(p.spawned.is_empty() && p.died.is_empty());
        // positions of live particles have unique ids
        let mut ids: Vec<u32> = p.particles.iter().map(|q| q.uid).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n);
    }

    #[test]
    fn child_emits_only_at_events_inside_its_time_window() {
        let mut c = child(1.0);
        c.update(1.0 / 60.0, None);
        assert!(c.particles.is_empty(), "a child never emits on its own");
        let at = Vec3::new(10.0, 20.0, 0.0);
        let events = [(0.5, at), (0.0, Vec3::X)];
        // the window (time, time+dt] of the first call does not contain either event
        c.emit_external(Drive::Events(&events, 1.0), 1.0 / 60.0);
        assert!(c.particles.is_empty());
        c.time = 0.49;
        c.emit_external(Drive::Events(&events, 1.0), 0.02);
        assert_eq!(c.particles.len(), 1);
        assert_eq!(c.particles[0].position, at);
        // probability 0 never emits
        c.time = 0.49;
        c.emit_external(Drive::Events(&events, 0.0), 0.02);
        assert_eq!(c.particles.len(), 1);
    }

    #[test]
    fn child_follows_parent_particles_at_its_rate() {
        let mut c = child(10.0);
        let at = [Vec3::new(1.0, 2.0, 0.0), Vec3::new(5.0, 6.0, 0.0)];
        // 10/s per follower, 2 followers, 1 s
        for _ in 0..60 {
            c.emit_external(Drive::Follow(&at), 1.0 / 60.0);
        }
        assert!((18..=22).contains(&c.particles.len()), "{}", c.particles.len());
        assert!(c.particles.iter().all(|p| at.contains(&p.position)));
        c.emit_external(Drive::Follow(&[]), 1.0);
        assert!((18..=22).contains(&c.particles.len()));
    }

    #[test]
    fn deterministic_for_a_seed() {
        let run = |seed| {
            let mut s = System::new(def(EX), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, seed);
            for _ in 0..120 {
                s.update(1.0 / 60.0, None);
            }
            s.particles.iter().map(|p| p.position.x).sum::<f32>()
        };
        assert_eq!(run(7), run(7));
        assert_ne!(run(7), run(8));
    }

    #[test]
    fn starttime_prewarms() {
        let j = EX.replace("\"starttime\":0", "\"starttime\":6");
        let s = System::new(def(&j), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 3);
        assert!(s.particles.len() > 40);
    }

    #[test]
    fn max_count_is_respected() {
        let j = EX.replace("\"maxcount\":500", "\"maxcount\":10");
        let mut s = System::new(def(&j), Overrides::default(), Vec3::ZERO, Vec2::new(1920.0, 1080.0), None, 3);
        for _ in 0..600 {
            s.update(1.0 / 60.0, None);
        }
        assert!(s.particles.len() <= 10);
    }

    #[test]
    fn unsupported_names_are_reported() {
        let d = def(r#"{"emitter":[{"name":"weird"}],"operator":[{"name":"weirdop"}]}"#);
        assert_eq!(d.unsupported, vec!["emitter:weird", "operator:weirdop"]);
    }
}
