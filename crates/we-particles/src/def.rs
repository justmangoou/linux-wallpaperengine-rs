use glam::Vec3;
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("particle definition: {0}")]
    Invalid(String),
}

/// `1`, `"1"`, `"1 2 3"`, `{"value": ..}` -> f32 (first component).
pub fn num(v: &Value) -> Option<f32> {
    match v {
        Value::Number(n) => n.as_f64().map(|x| x as f32),
        Value::String(s) => s.split_whitespace().next()?.parse().ok(),
        Value::Bool(b) => Some(*b as u8 as f32),
        Value::Object(o) => o.get("value").and_then(num),
        _ => None,
    }
}

/// `"x y z"`, `[x,y,z]`, a single number (splat) or `{"value": ..}` -> Vec3.
pub fn vec3(v: &Value) -> Option<Vec3> {
    match v {
        Value::Number(_) => num(v).map(Vec3::splat),
        Value::String(s) => {
            let p: Vec<f32> =
                s.split(|c: char| c.is_whitespace() || c == ',').filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
            match p.len() {
                1 => Some(Vec3::splat(p[0])),
                2 => Some(Vec3::new(p[0], p[1], 0.0)),
                n if n >= 3 => Some(Vec3::new(p[0], p[1], p[2])),
                _ => None,
            }
        }
        Value::Array(a) if a.len() >= 2 => Some(Vec3::new(num(&a[0])?, num(&a[1])?, a.get(2).and_then(num).unwrap_or(0.0))),
        Value::Object(o) => o.get("value").and_then(vec3),
        _ => None,
    }
}

/// The number at `key` of the JSON object, or `default`.
fn float_or(object: &Value, key: &str, default: f32) -> f32 {
    object.get(key).and_then(num).unwrap_or(default)
}
fn bool_or(object: &Value, key: &str, default: bool) -> bool {
    match object.get(key) {
        Some(Value::Bool(v)) => *v,
        Some(v) => num(v).map_or(default, |n| n != 0.0),
        None => default,
    }
}
fn vec3_or(object: &Value, key: &str, default: Vec3) -> Vec3 {
    object.get(key).and_then(vec3).unwrap_or(default)
}

#[derive(Debug, Clone)]
pub struct Emitter {
    pub kind: EmitterKind,
    pub rate: f32,
    pub origin: Vec3,
    pub directions: Vec3,
    pub distance_min: Vec3,
    pub distance_max: Vec3,
    pub sign: [i32; 3],
    pub speed_min: f32,
    pub speed_max: f32,
    pub instantaneous: u32,
    pub delay: f32,
    pub duration: f32,
    pub control_point: i32,
    pub flags: u32,
    pub periodic_duration: (f32, f32),
    pub periodic_delay: (f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitterKind {
    Box,
    Sphere,
}

#[derive(Debug, Clone)]
pub enum Initializer {
    LifetimeRandom {
        min: f32,
        max: f32,
    },
    SizeRandom {
        min: f32,
        max: f32,
        exponent: f32,
    },
    AlphaRandom {
        min: f32,
        max: f32,
    },
    ColorRandom {
        min: Vec3,
        max: Vec3,
    },
    VelocityRandom {
        min: Vec3,
        max: Vec3,
    },
    RotationRandom {
        min: Vec3,
        max: Vec3,
    },
    AngularVelocityRandom {
        min: Vec3,
        max: Vec3,
        exponent: f32,
    },
    TurbulentVelocityRandom {
        speed_min: f32,
        speed_max: f32,
        offset: f32,
        scale: f32,
        time_scale: f32,
        phase_min: f32,
        phase_max: f32,
        forward: Vec3,
        right: Vec3,
    },
}

#[derive(Debug, Clone)]
pub struct Oscillate {
    pub freq: (f32, f32),
    pub scale: (f32, f32),
    pub phase: (f32, f32),
    pub mask: Vec3,
}

#[derive(Debug, Clone)]
pub enum Operator {
    Movement { drag: f32, gravity: Vec3 },
    AngularMovement { drag: f32, force: Vec3 },
    AlphaFade { fade_in: f32, fade_out: f32 },
    SizeChange { start_time: f32, end_time: f32, start: f32, end: f32 },
    AlphaChange { start_time: f32, end_time: f32, start: f32, end: f32 },
    ColorChange { start_time: f32, end_time: f32, start: Vec3, end: Vec3 },
    Turbulence { scale: f32, speed_min: f32, speed_max: f32, time_scale: f32, mask: Vec3, phase_min: f32, phase_max: f32 },
    ControlPointAttract { control_point: i32, origin: Vec3, scale: f32, threshold: f32 },
    Vortex(Vortex),
    OscillateAlpha(Oscillate),
    OscillateSize(Oscillate),
    OscillatePosition(Oscillate),
}

/// `vortex` / `vortex_v2`: spins the particles around a centre (a control point plus offset).
#[derive(Debug, Clone)]
pub struct Vortex {
    pub control_point: i32,
    /// 1 = infinite axis (a cylinder instead of a sphere), 2 = keep the distance to the centre, 4 = ring shape.
    pub flags: u32,
    pub axis: Vec3,
    pub offset: Vec3,
    pub distance_inner: f32,
    pub distance_outer: f32,
    pub speed_inner: f32,
    pub speed_outer: f32,
    pub center_force: f32,
    pub ring_radius: f32,
    pub ring_width: f32,
    pub ring_pull_distance: f32,
    pub ring_pull_force: f32,
    /// `audioprocessingmode`: above zero the operator only acts with audio, which upstream does not implement either.
    pub audio_mode: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct ControlPointDef {
    pub id: i32,
    pub offset: Vec3,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RendererKind {
    Sprite,
    SpriteTrail {
        length: f32,
        max_length: f32,
        min_length: f32,
    },
    /// `rope` (and `ropetrail`, `trail` set): the particles, in spawn order, joined into one ribbon.
    Rope {
        subdivision: u32,
        uv_scale: f32,
        uv_scrolling: bool,
        uv_smoothing: bool,
        trail: bool,
        /// `ropetrail`: positions of its history every particle keeps (`segments`), and the time they span (`length`, seconds).
        segments: u32,
        length: f32,
    },
}

#[derive(Debug, Clone)]
pub struct Child {
    pub name: String,
    pub kind: String,
    pub origin: Vec3,
    pub scale: Vec3,
    pub angles: Vec3,
    pub max_count: Option<u32>,
    /// Chance that an event (`eventspawn` / `eventdeath`) actually produces a child.
    pub probability: f32,
}

impl Def {
    /// Every particle lives equally long (the rope's UV smoothing needs that).
    pub fn uniform_lifetimes(&self) -> bool {
        self.initializers.iter().any(|i| matches!(i, Initializer::LifetimeRandom { min, max } if min == max))
    }
}

/// A parsed particle system (`particles/*.json`).
#[derive(Debug, Clone)]
pub struct Def {
    pub material: String,
    pub max_count: u32,
    pub start_time: f32,
    pub emitters: Vec<Emitter>,
    pub initializers: Vec<Initializer>,
    pub operators: Vec<Operator>,
    pub control_points: Vec<ControlPointDef>,
    pub renderer: RendererKind,
    pub flags: u32,
    pub animation_mode: String,
    pub sequence_multiplier: f32,
    pub children: Vec<Child>,
    /// Names of emitters/initializers/operators that this crate does not implement.
    pub unsupported: Vec<String>,
}

fn parse_emitters(j: &Value, unsupported: &mut Vec<String>) -> Vec<Emitter> {
    let mut emitters = vec![];
    for e in j.get("emitter").and_then(Value::as_array).into_iter().flatten() {
        let name = e.get("name").and_then(Value::as_str).unwrap_or("");
        let kind = match name {
            "boxrandom" => EmitterKind::Box,
            "sphererandom" => EmitterKind::Sphere,
            other => {
                unsupported.push(format!("emitter:{other}"));
                continue;
            }
        };
        let sign = e.get("sign").and_then(vec3).unwrap_or(Vec3::ZERO);
        emitters.push(Emitter {
            kind,
            rate: float_or(e, "rate", 5.0),
            origin: vec3_or(e, "origin", Vec3::ZERO),
            directions: vec3_or(e, "directions", Vec3::ONE),
            distance_min: vec3_or(e, "distancemin", Vec3::ZERO),
            distance_max: vec3_or(e, "distancemax", Vec3::splat(256.0)),
            sign: [sign.x as i32, sign.y as i32, sign.z as i32],
            speed_min: float_or(e, "speedmin", 0.0),
            speed_max: float_or(e, "speedmax", 0.0),
            instantaneous: float_or(e, "instantaneous", 0.0).max(0.0) as u32,
            delay: float_or(e, "delay", 0.0),
            duration: float_or(e, "duration", 0.0),
            control_point: float_or(e, "controlpoint", -1.0) as i32,
            flags: float_or(e, "flags", 0.0) as u32,
            periodic_duration: (float_or(e, "minperiodicduration", 0.0), float_or(e, "maxperiodicduration", 0.0)),
            periodic_delay: (float_or(e, "minperiodicdelay", 0.0), float_or(e, "maxperiodicdelay", 0.0)),
        });
    }
    emitters
}

fn parse_initializers(j: &Value, unsupported: &mut Vec<String>) -> Vec<Initializer> {
    let mut initializers = vec![];
    for i in j.get("initializer").and_then(Value::as_array).into_iter().flatten() {
        let name = i.get("name").and_then(Value::as_str).unwrap_or("");
        let init = match name {
            "lifetimerandom" => Initializer::LifetimeRandom { min: float_or(i, "min", 1.0), max: float_or(i, "max", 1.0) },
            "sizerandom" => Initializer::SizeRandom {
                min: float_or(i, "min", 20.0),
                max: float_or(i, "max", 20.0),
                exponent: float_or(i, "exponent", 1.0),
            },
            "alpharandom" => Initializer::AlphaRandom { min: float_or(i, "min", 1.0), max: float_or(i, "max", 1.0) },
            "colorrandom" => Initializer::ColorRandom {
                min: vec3_or(i, "min", Vec3::splat(255.0)) / 255.0,
                max: vec3_or(i, "max", Vec3::splat(255.0)) / 255.0,
            },
            "velocityrandom" => Initializer::VelocityRandom { min: vec3_or(i, "min", Vec3::ZERO), max: vec3_or(i, "max", Vec3::ZERO) },
            "rotationrandom" => Initializer::RotationRandom {
                min: vec3_or(i, "min", Vec3::ZERO),
                max: vec3_or(i, "max", Vec3::new(0.0, 0.0, std::f32::consts::TAU)),
            },
            "angularvelocityrandom" => Initializer::AngularVelocityRandom {
                min: vec3_or(i, "min", Vec3::ZERO),
                max: vec3_or(i, "max", Vec3::ZERO),
                exponent: float_or(i, "exponent", 1.0),
            },
            "turbulentvelocityrandom" => Initializer::TurbulentVelocityRandom {
                speed_min: float_or(i, "speedmin", 100.0),
                speed_max: float_or(i, "speedmax", 250.0),
                offset: float_or(i, "offset", 0.0),
                scale: float_or(i, "scale", 1.0),
                time_scale: float_or(i, "timescale", 1.0),
                phase_min: float_or(i, "phasemin", 0.0),
                phase_max: float_or(i, "phasemax", 0.1),
                forward: vec3_or(i, "forward", Vec3::new(0.0, 1.0, 0.0)),
                right: vec3_or(i, "right", Vec3::new(0.0, 0.0, 1.0)),
            },
            other => {
                unsupported.push(format!("initializer:{other}"));
                continue;
            }
        };
        initializers.push(init);
    }
    initializers
}

fn parse_operators(j: &Value, unsupported: &mut Vec<String>) -> Vec<Operator> {
    let osc = |o: &Value| Oscillate {
        freq: (float_or(o, "frequencymin", 0.0), float_or(o, "frequencymax", 10.0)),
        scale: (float_or(o, "scalemin", 0.0), float_or(o, "scalemax", 1.0)),
        phase: (float_or(o, "phasemin", 0.0), float_or(o, "phasemax", 0.0)),
        mask: vec3_or(o, "mask", Vec3::ONE),
    };
    let mut operators = vec![];
    for p in j.get("operator").and_then(Value::as_array).into_iter().flatten() {
        let name = p.get("name").and_then(Value::as_str).unwrap_or("");
        let op = match name {
            "movement" => Operator::Movement { drag: float_or(p, "drag", 0.0), gravity: vec3_or(p, "gravity", Vec3::ZERO) },
            "angularmovement" => Operator::AngularMovement { drag: float_or(p, "drag", 0.0), force: vec3_or(p, "force", Vec3::ZERO) },
            "alphafade" => Operator::AlphaFade { fade_in: float_or(p, "fadeintime", 0.5), fade_out: float_or(p, "fadeouttime", 0.5) },
            "sizechange" => Operator::SizeChange {
                start_time: float_or(p, "starttime", 0.0),
                end_time: float_or(p, "endtime", 1.0),
                start: float_or(p, "startvalue", 1.0),
                end: float_or(p, "endvalue", 0.0),
            },
            "alphachange" => Operator::AlphaChange {
                start_time: float_or(p, "starttime", 0.0),
                end_time: float_or(p, "endtime", 1.0),
                start: float_or(p, "startvalue", 1.0),
                end: float_or(p, "endvalue", 0.0),
            },
            "colorchange" => Operator::ColorChange {
                start_time: float_or(p, "starttime", 0.0),
                end_time: float_or(p, "endtime", 1.0),
                start: vec3_or(p, "startvalue", Vec3::ONE),
                end: vec3_or(p, "endvalue", Vec3::ONE),
            },
            "turbulence" => Operator::Turbulence {
                scale: float_or(p, "scale", 0.01),
                speed_min: float_or(p, "speedmin", 500.0),
                speed_max: float_or(p, "speedmax", 1000.0),
                time_scale: float_or(p, "timescale", 1.0),
                mask: vec3_or(p, "mask", Vec3::ONE),
                phase_min: float_or(p, "phasemin", 0.0),
                phase_max: float_or(p, "phasemax", 0.0),
            },
            "controlpointattract" => Operator::ControlPointAttract {
                control_point: float_or(p, "controlpoint", 0.0) as i32,
                origin: vec3_or(p, "origin", Vec3::ZERO),
                scale: float_or(p, "scale", 1.0),
                threshold: float_or(p, "threshold", 512.0),
            },
            "vortex" | "vortex_v2" => Operator::Vortex(Vortex {
                control_point: float_or(p, "controlpoint", 0.0) as i32,
                flags: float_or(p, "flags", 0.0) as u32,
                axis: vec3_or(p, "axis", Vec3::Z),
                offset: vec3_or(p, "offset", Vec3::ZERO),
                distance_inner: float_or(p, "distanceinner", 500.0),
                distance_outer: float_or(p, "distanceouter", 650.0),
                speed_inner: float_or(p, "speedinner", 2500.0),
                speed_outer: float_or(p, "speedouter", 0.0),
                center_force: float_or(p, "centerforce", 1.0),
                ring_radius: float_or(p, "ringradius", 300.0),
                ring_width: float_or(p, "ringwidth", 50.0),
                ring_pull_distance: float_or(p, "ringpulldistance", 50.0),
                ring_pull_force: float_or(p, "ringpullforce", 10.0),
                audio_mode: float_or(p, "audioprocessingmode", 0.0) as i32,
            }),
            "oscillatealpha" => Operator::OscillateAlpha(osc(p)),
            "oscillatesize" => Operator::OscillateSize(osc(p)),
            "oscillateposition" => Operator::OscillatePosition(osc(p)),
            other => {
                unsupported.push(format!("operator:{other}"));
                continue;
            }
        };
        operators.push(op);
    }
    operators
}

fn parse_control_points(j: &Value) -> Vec<ControlPointDef> {
    j.get("controlpoint")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| ControlPointDef {
            id: float_or(c, "id", 0.0) as i32,
            offset: vec3_or(c, "offset", Vec3::ZERO),
            flags: float_or(c, "flags", 0.0) as u32,
        })
        .collect()
}

fn parse_renderer(j: &Value) -> RendererKind {
    j.get("renderer")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .map(|r| match r.get("name").and_then(Value::as_str).unwrap_or("sprite") {
            "spritetrail" => RendererKind::SpriteTrail {
                length: float_or(r, "length", 0.05),
                max_length: float_or(r, "maxlength", 10.0),
                min_length: float_or(r, "minlength", 0.0),
            },
            name @ ("rope" | "ropetrail") => RendererKind::Rope {
                // a ropetrail's history points already are the spline's points
                subdivision: (float_or(r, "subdivision", if name == "rope" { 3.0 } else { 1.0 }).max(1.0)) as u32,
                uv_scale: float_or(r, "uvscale", 1.0),
                uv_scrolling: bool_or(r, "uvscrolling", false),
                uv_smoothing: bool_or(r, "uvsmoothing", true),
                trail: name == "ropetrail",
                segments: (float_or(r, "segments", 4.0).max(2.0)) as u32,
                length: float_or(r, "length", 1.0).max(0.01),
            },
            _ => RendererKind::Sprite,
        })
        .unwrap_or(RendererKind::Sprite)
}

fn parse_children(j: &Value) -> Vec<Child> {
    j.get("children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| Child {
            name: c.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            kind: c.get("type").and_then(Value::as_str).unwrap_or("static").to_string(),
            origin: vec3_or(c, "origin", Vec3::ZERO),
            scale: vec3_or(c, "scale", Vec3::ONE),
            angles: vec3_or(c, "angles", Vec3::ZERO),
            max_count: c.get("maxcount").and_then(num).map(|n| n as u32),
            probability: c.get("probability").and_then(num).unwrap_or(1.0),
        })
        .collect()
}

/// Parse a particle definition. Emitters, initializers and operators this crate does not implement are skipped and
/// listed in [`Def::unsupported`].
pub fn parse(j: &Value) -> Result<Def, Error> {
    let o = j.as_object().ok_or_else(|| Error::Invalid("not an object".into()))?;
    let mut unsupported = vec![];
    let emitters = parse_emitters(j, &mut unsupported);
    let initializers = parse_initializers(j, &mut unsupported);
    let operators = parse_operators(j, &mut unsupported);

    Ok(Def {
        material: o.get("material").and_then(Value::as_str).unwrap_or("").to_string(),
        max_count: float_or(j, "maxcount", 20.0).max(0.0) as u32,
        start_time: float_or(j, "starttime", 0.0),
        emitters,
        initializers,
        operators,
        control_points: parse_control_points(j),
        renderer: parse_renderer(j),
        flags: float_or(j, "flags", 0.0) as u32,
        animation_mode: o.get("animationmode").and_then(Value::as_str).unwrap_or("loop").to_string(),
        sequence_multiplier: float_or(j, "sequencemultiplier", 1.0),
        children: parse_children(j),
        unsupported,
    })
}
