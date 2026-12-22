//! Planning for particle objects: parse the particle definition + material, resolve the instance
//! overrides and compute the object transform. The simulation itself lives in `we-particles`.

use crate::textures::TextureStore;
use glam::{Mat4, Vec2, Vec3};
use std::collections::BTreeMap;
use we_particles::{Def, Overrides};
use we_scene::*;

#[derive(Debug, Clone)]
pub struct ParticlePlan {
    pub id: i32,
    pub name: String,
    pub file: String,
    pub def: Def,
    pub overrides: Overrides,
    /// Object origin in scene-centred, y-up coordinates.
    pub origin: Vec3,
    pub scale: Vec3,
    pub angles: Vec3,
    pub shader: String,
    pub combos: BTreeMap<String, i32>,
    pub blending: Blending,
    pub textures: BTreeMap<i32, String>,
    pub constants: BTreeMap<String, Setting>,
    pub brightness: f32,
    pub parallax_depth: Vec2,
    pub visible: Setting,
    pub seed: u64,
    /// `(frames, duration, cols, rows)` when the particle texture is a spritesheet.
    pub sheet: Option<(u32, f32, u32, u32)>,
    pub perspective: bool,
    /// For a child system: index of the parent plan (in the same list), how it is driven and the event probability.
    pub link: Option<(usize, Link, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Emit when a parent particle is born.
    Spawn,
    /// Emit when a parent particle dies.
    Death,
    /// Emit continuously at every live parent particle.
    Follow,
}

fn setting_f32(o: &serde_json::Value, key: &str, props: &Properties, d: f32) -> f32 {
    setting(o, key, props, Value::Float(d)).resolve(props).as_f32()
}

/// Plan a particle object: the system itself, followed by its child systems (parents always precede their children;
/// `link` indices are relative to the returned list).
pub fn plan_particle(
    obj: &Object,
    raw: &serde_json::Value,
    tex: &mut TextureStore,
    props: &Properties,
    scene_w: f32,
    scene_h: f32,
) -> Vec<ParticlePlan> {
    let Some(file) = raw.get("particle").and_then(|f| f.as_str()).map(str::to_string) else { return vec![] };
    let Some(def) = load_def(tex, &file) else { return vec![] };
    let io = raw.get("instanceoverride").cloned().unwrap_or(serde_json::Value::Null);
    let colorn = if io.is_null() { Value::Vec3([1.0; 3]) } else { setting(&io, "colorn", props, Value::Vec3([1.0; 3])).resolve(props) };
    let overrides = Overrides {
        alpha: setting_f32(&io, "alpha", props, 1.0),
        size: setting_f32(&io, "size", props, 1.0),
        lifetime: setting_f32(&io, "lifetime", props, 1.0),
        speed: setting_f32(&io, "speed", props, 1.0),
        rate: setting_f32(&io, "rate", props, 1.0),
        count: setting_f32(&io, "count", props, 1.0),
        color: Vec3::from(colorn.as_vec3()),
    };
    // authored origin is top-left/y-down screen space; the particle works centred, y-up
    let o = obj.origin.resolve(props).as_vec3();
    let origin = Vec3::new(o[0] - scene_w / 2.0, scene_h / 2.0 - o[1], o[2]);
    let scale = Vec3::from(obj.scale.resolve(props).as_vec3());
    let angles = Vec3::from(obj.angles.resolve(props).as_vec3());
    let pd = raw
        .get("parallaxDepth")
        .map(|_| setting(raw, "parallaxDepth", props, Value::Vec2([0.0; 2])).resolve(props).as_vec2())
        .unwrap_or([0.0; 2]);
    let seed = 0x5eed ^ (obj.id as u64).wrapping_mul(0x9E3779B97F4A7C15);

    let base = Base { obj, props, parallax_depth: Vec2::from(pd) };
    let Some(parent) = build_plan(tex, &base, &file, def, overrides, origin, scale, angles, seed) else { return vec![] };
    let mut plans = vec![parent];
    let children_on = std::env::var_os("WE_DEBUG_NO_CHILDREN").is_none();
    // children (depth-first, bounded so a self-referencing definition cannot loop)
    let mut i = 0;
    while children_on && i < plans.len() && plans.len() < 16 {
        let parent = plans[i].clone();
        for (ci, child) in parent.def.children.iter().enumerate() {
            let link = match child.kind.as_str() {
                "eventspawn" => Some(Link::Spawn),
                "eventdeath" => Some(Link::Death),
                "eventfollow" => Some(Link::Follow),
                "static" => None,
                other => {
                    log::warn!("particle {}: child type '{other}' not supported", parent.file);
                    continue;
                }
            };
            if child.name.is_empty() {
                continue;
            }
            let Some(def) = load_def(tex, &child.name) else { continue };
            // the child inherits the look overrides of the object, but not its emission rate or count
            let ov = Overrides { rate: 1.0, count: 1.0, ..parent.overrides };
            let local = Vec3::new(child.origin.x, -child.origin.y, child.origin.z);
            let seed = parent.seed ^ ((ci as u64 + 1 + 17 * i as u64).wrapping_mul(0xA24BAED4963EE407));
            let Some(mut plan) =
                build_plan(tex, &base, &child.name, def, ov, parent.origin + local, child.scale, parent.angles + child.angles, seed)
            else {
                continue;
            };
            plan.link = link.map(|l| (i, l, child.probability.clamp(0.0, 1.0)));
            plan.visible = parent.visible.clone();
            plans.push(plan);
        }
        i += 1;
    }
    plans
}

fn load_def(tex: &TextureStore, file: &str) -> Option<Def> {
    let json = tex.vfs().read_json(file).ok()?;
    let def = match we_particles::parse(&json) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("particle {file}: {e}");
            return None;
        }
    };
    if !def.unsupported.is_empty() {
        log::warn!("particle {file}: unsupported {:?}", def.unsupported);
    }
    Some(def)
}

struct Base<'a> {
    obj: &'a Object,
    props: &'a Properties,
    parallax_depth: Vec2,
}

#[allow(clippy::too_many_arguments)]
fn build_plan(
    tex: &mut TextureStore,
    b: &Base,
    file: &str,
    def: Def,
    overrides: Overrides,
    origin: Vec3,
    scale: Vec3,
    angles: Vec3,
    seed: u64,
) -> Option<ParticlePlan> {
    let (obj, props, vfs) = (b.obj, b.props, tex.vfs());
    let file = file.to_string();
    let material = match parse_material(vfs, &def.material, props) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("particle {file}: material {}: {e}", def.material);
            return None;
        }
    };
    let pass = material.passes.first()?.clone();

    let brightness = pass.constants.get("ui_editor_properties_overbright").map(|s| s.resolve(props).as_f32()).unwrap_or(1.0);

    let mut combos = pass.combos.clone();
    combos.insert("THICKFORMAT".into(), 1);
    let mut shader = pass.shader.clone();
    let mut sheet = None;
    if let Some(name) = pass.textures.values().next() {
        if let Some(info) = tex.info(name) {
            if let Some((n, c, r, dur)) = info.sheet {
                sheet = Some((n, dur, c, r));
            }
        }
    }
    if sheet.is_some() {
        combos.insert("SPRITESHEET".into(), 1);
    }
    match &def.renderer {
        we_particles::RendererKind::Rope { trail, .. } => {
            shader = "genericropeparticle".into();
            if *trail {
                combos.insert("TRAILRENDERER".into(), 1);
            }
        }
        we_particles::RendererKind::SpriteTrail { .. } => {
            combos.insert("TRAILRENDERER".into(), 1);
        }
        _ => {}
    }

    Some(ParticlePlan {
        id: obj.id,
        name: obj.name.clone(),
        file,
        perspective: def.flags & 4 != 0,
        def,
        overrides,
        origin,
        scale,
        angles,
        shader,
        combos,
        blending: pass.blending,
        textures: pass.textures.clone(),
        constants: pass.constants.clone(),
        brightness,
        parallax_depth: b.parallax_depth,
        visible: obj.visible.clone(),
        seed,
        sheet,
        link: None,
    })
}

/// Model matrix of a particle system: translate, rotate z/y/x with y-flipped conventions, then scale. As in upstream the
/// scale applies to everything the system draws, sprite sizes included.
pub fn model_matrix(p: &ParticlePlan) -> Mat4 {
    Mat4::from_translation(p.origin)
        * Mat4::from_rotation_z(-p.angles.z)
        * Mat4::from_rotation_y(p.angles.y)
        * Mat4::from_rotation_x(-p.angles.x)
        * Mat4::from_scale(p.scale)
}
