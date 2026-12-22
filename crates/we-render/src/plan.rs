//! CPU-side render planning: turns a parsed scene into an ordered list of image
//! objects, each with its geometry and the list of passes to run. This mirrors
//! upstream's `CScene`/`CImage::setup`/`setupPasses`, minus any GPU calls.

use crate::textures::TextureStore;
use glam::camera::rh::{proj::opengl, view::look_at_mat4};
use glam::{Mat4, Vec2, Vec3};
use std::collections::BTreeMap;
use we_scene::*;

#[derive(Debug, Clone)]
pub struct Geometry {
    /// Scene-space quad (6 vertices, xyz) used by the final pass.
    pub scene_pos: [[f32; 3]; 6],
    /// Texture-space quad for the first pass (0..size, y-up) and its texcoords.
    pub copy_pos: [[f32; 3]; 6],
    pub copy_uv: [[f32; 2]; 6],
}

pub const PASS_POS: [[f32; 3]; 6] =
    [[-1.0, 1.0, 0.0], [-1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, -1.0, 0.0], [1.0, -1.0, 0.0]];
pub const PASS_UV: [[f32; 2]; 6] = [[0.0, 1.0], [0.0, 0.0], [1.0, 1.0], [1.0, 1.0], [0.0, 0.0], [1.0, 0.0]];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    /// First pass: draws the source image into the composite buffer.
    Copy,
    /// Subsequent passes: full-buffer quad.
    Pass,
    /// Final pass: draws the composite into the scene buffer.
    Screen,
}

/// Most effects of one image that scripts can switch (the pass lists of all 2^n combinations are prepared up front).
const MAX_TOGGLES: usize = 8;

#[derive(Debug, Clone)]
pub struct PassPlan {
    pub shader: String,
    pub combos: BTreeMap<String, i32>,
    /// index -> texture name (`_rt_*`, `_alias_*`, or a file under `materials/`)
    pub textures: BTreeMap<i32, String>,
    pub binds: BTreeMap<i32, String>,
    pub constants: BTreeMap<String, Setting>,
    pub blending: Blending,
    pub cullmode: Culling,
    pub space: Space,
    /// Where this pass renders to.
    pub draw_to: String,
    /// Texture feeding index 0 when nothing else is bound there.
    pub input: String,
    /// Input to use for the `previous` bind.
    pub previous: Option<String>,
    /// Effect index (for scoping effect-local FBO names), None for the base material.
    pub effect: Option<usize>,
    pub is_last: bool,
}

#[derive(Debug, Clone)]
pub struct FboPlan {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub flags: u32,
}

#[derive(Debug, Clone)]
pub struct ImagePlan {
    pub id: i32,
    pub name: String,
    pub size: Vec2,
    pub geometry: Geometry,
    pub base_texture: Option<String>,
    pub passes: Vec<PassPlan>,
    /// Effect indices a script can show/hide at run time, and the pass lists for the other combinations of them
    /// (bit k of the mask = `toggles[k]` hidden). `passes` is the combination in `default_hidden`.
    pub toggles: Vec<usize>,
    pub default_hidden: u32,
    pub variants: Vec<(u32, Vec<PassPlan>)>,
    /// Id of every effect of the object, by effect index.
    pub effect_ids: Vec<i32>,
    /// Image-scoped FBOs (composite A/B), keyed by name.
    pub fbos: Vec<FboPlan>,
    /// Effect-scoped FBOs: (effect index, fbo).
    pub effect_fbos: Vec<(usize, FboPlan)>,
    pub mvp_screen: Mat4,
    pub mvp_copy: Mat4,
    pub brightness: f32,
    pub alpha: f32,
    pub color: [f32; 3],
    pub passthrough: bool,
    /// Bind-pose puppet mesh drawn by the first (copy) pass instead of the quad.
    pub puppet: Option<std::rc::Rc<crate::puppet::Puppet>>,
    pub placement: Placement,
    /// Hidden at start (its `visible` is a script-driven property that currently reads false).
    pub hidden_initially: bool,
    pub layers: Vec<crate::puppet::Layer>,
    pub parent: Option<i32>,
    pub attachment: Option<String>,
    /// Camera-parallax depth of the layer (scene.json `parallaxDepth`).
    pub parallax_depth: Vec2,
}

#[derive(Debug, Clone)]
pub struct ScenePlan {
    pub width: u32,
    pub height: u32,
    pub clear: [f32; 3],
    pub ambient: [f32; 3],
    pub skylight: [f32; 3],
    pub images: Vec<ImagePlan>,
    pub particles: Vec<crate::particles::ParticlePlan>,
    /// Draw order across both kinds.
    pub order: Vec<Item>,
    /// Camera view-projection (scene space -> clip).
    pub view_projection: Mat4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Image(usize),
    Particle(usize),
}

pub struct PlanOptions<'a> {
    pub props: &'a Properties,
    pub skip_effects: Vec<i32>,
    pub base_only: bool,
    pub only_object: Option<i32>,
    pub skip_objects: Vec<i32>,
    pub no_particles: bool,
    /// Output size used when the scene projection is `auto`.
    pub output_size: (u32, u32),
}

fn rotate2(v: Vec2, a: f32) -> Vec2 {
    let (s, c) = a.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

#[derive(Debug, Clone, Copy)]
pub struct Xf {
    pub origin: Vec3,
    pub scale: Vec3,
    pub angle: f32,
}

/// Script-driven replacements for an object's transform.
#[derive(Debug, Clone, Copy, Default)]
pub struct XfOverride {
    pub origin: Option<Vec3>,
    pub scale: Option<Vec3>,
    pub angles: Option<Vec3>,
}

pub type XfOverrides = std::collections::HashMap<i32, XfOverride>;

fn local_xf(o: &Object, props: &Properties, ov: &XfOverrides) -> Xf {
    let over = ov.get(&o.id).copied().unwrap_or_default();
    let origin = over.origin.unwrap_or_else(|| Vec3::from(o.origin.resolve(props).as_vec3()));
    let (scale, angles) = match &o.kind {
        ObjectKind::Image(i) => (i.scale.resolve(props).as_vec3(), i.angles.resolve(props).as_vec3()),
        _ => (o.scale.resolve(props).as_vec3(), o.angles.resolve(props).as_vec3()),
    };
    let scale = over.scale.unwrap_or_else(|| Vec3::from(scale));
    let angle = over.angles.map(|a| a.z).unwrap_or(angles[2]);
    Xf { origin, scale, angle }
}

pub fn resolve_xf(objs: &[Object], o: &Object, props: &Properties, ov: &XfOverrides) -> Xf {
    let mut chain = vec![o];
    let mut cur = o;
    while let Some(p) = cur.parent {
        if chain.len() > 32 {
            break;
        }
        match objs.iter().find(|x| x.id == p) {
            Some(po) => {
                chain.push(po);
                cur = po;
            }
            None => break,
        }
    }
    let mut res = local_xf(chain[chain.len() - 1], props, ov);
    for c in chain.iter().rev().skip(1) {
        let mut l = local_xf(c, props, ov);
        let off = rotate2(Vec2::new(l.origin.x * res.scale.x, l.origin.y * res.scale.y), res.angle);
        l.origin.x = res.origin.x + off.x;
        l.origin.y = res.origin.y + off.y;
        l.origin.z = res.origin.z + l.origin.z * res.scale.z;
        res = Xf { origin: l.origin, scale: l.scale * res.scale, angle: l.angle + res.angle };
    }
    res
}

/// Everything needed to (re)compute where an image lands on the scene for a given transform.
#[derive(Debug, Clone)]
pub struct Placement {
    pub size: Vec2,
    pub alignment: String,
    pub fullscreen: bool,
    pub sw: f32,
    pub sh: f32,
    /// Camera view-projection.
    pub view: Mat4,
}

impl Placement {
    /// Scene-space quad (two triangles) and the screen MVP for object transform `xf`
    /// (mirrors `CImage::updateScenePosition`).
    pub fn place(&self, xf: &Xf) -> ([[f32; 3]; 6], Mat4) {
        let (sw, sh) = (self.sw, self.sh);
        let origin = if self.fullscreen { Vec3::new(sw / 2.0, sh / 2.0, 0.0) } else { xf.origin };
        let scaled = self.size * Vec2::new(xf.scale.x, xf.scale.y);
        let (mut left_x, mut top_y, mut right_x, mut bottom_y) =
            (origin.x - scaled.x / 2.0, origin.y - scaled.y / 2.0, origin.x + scaled.x / 2.0, origin.y + scaled.y / 2.0);
        let al = self.alignment.as_str();
        if al.contains("top") {
            top_y -= scaled.y / 2.0;
            bottom_y -= scaled.y / 2.0;
        } else if al.contains("bottom") {
            top_y += scaled.y / 2.0;
            bottom_y += scaled.y / 2.0;
        }
        if al.contains("left") {
            left_x += scaled.x / 2.0;
            right_x += scaled.x / 2.0;
        } else if al.contains("right") {
            left_x -= scaled.x / 2.0;
            right_x -= scaled.x / 2.0;
        }
        left_x -= sw / 2.0;
        top_y = sh / 2.0 - top_y;
        right_x -= sw / 2.0;
        bottom_y = sh / 2.0 - bottom_y;
        let scene_pos = [
            [left_x, top_y, 0.0],
            [left_x, bottom_y, 0.0],
            [right_x, top_y, 0.0],
            [right_x, top_y, 0.0],
            [left_x, bottom_y, 0.0],
            [right_x, bottom_y, 0.0],
        ];
        let center = Vec3::new((left_x + right_x) / 2.0, (top_y + bottom_y) / 2.0, 0.0);
        let rot = if xf.angle != 0.0 {
            Mat4::from_translation(center) * Mat4::from_rotation_z(-xf.angle) * Mat4::from_translation(-center)
        } else {
            Mat4::IDENTITY
        };
        (scene_pos, self.view * rot)
    }
}

/// A material pass's textures, the user-chosen ones (`usertextures`) over the authored ones.
fn pass_textures(p: &MaterialPass) -> BTreeMap<i32, String> {
    let mut t = p.textures.clone();
    t.extend(p.usertextures.iter().map(|(k, v)| (*k, v.clone())));
    t
}

fn is_rt(n: &str) -> bool {
    n.starts_with("_rt_") || n.starts_with("_alias_")
}

/// Render order: dependencies first, then the object, without duplicates.
fn render_order(objs: &[Object]) -> Vec<usize> {
    fn visit(objs: &[Object], i: usize, out: &mut Vec<usize>, depth: usize) {
        if depth > 64 {
            return;
        }
        for d in &objs[i].dependencies {
            if *d == objs[i].id {
                continue;
            }
            if let Some(j) = objs.iter().position(|o| o.id == *d) {
                visit(objs, j, out, depth + 1);
            }
        }
        if !out.contains(&i) {
            out.push(i);
        }
    }
    let mut out = vec![];
    for i in 0..objs.len() {
        visit(objs, i, &mut out, 0);
    }
    out
}

fn parse_layers(j: &serde_json::Value) -> Vec<crate::puppet::Layer> {
    let Some(a) = j.as_array() else { return vec![] };
    let num = |v: Option<&serde_json::Value>, d: f32| -> f32 {
        match v {
            Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(d as f64) as f32,
            Some(serde_json::Value::Object(o)) => o.get("value").and_then(|x| x.as_f64()).map(|x| x as f32).unwrap_or(d),
            _ => d,
        }
    };
    let flag = |v: Option<&serde_json::Value>, d: bool| -> bool {
        match v {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Object(o)) => o.get("value").and_then(|x| x.as_bool()).unwrap_or(d),
            _ => d,
        }
    };
    a.iter()
        .map(|l| crate::puppet::Layer {
            animation: l.get("animation").and_then(|x| x.as_i64()).unwrap_or(-1) as i32,
            rate: num(l.get("rate"), 1.0),
            blend: num(l.get("blend"), 1.0),
            additive: flag(l.get("additive"), false),
            visible: flag(l.get("visible"), true),
        })
        .collect()
}

pub fn build(scene: &Scene, tex: &mut TextureStore, opts: &PlanOptions) -> ScenePlan {
    let props = opts.props;
    let cam = &scene.camera;
    let (mut width, mut height) = (cam.width as f32, cam.height as f32);
    if cam.auto_size {
        let mut ext = Vec2::ZERO;
        for o in &scene.objects {
            if let ObjectKind::Image(i) = &o.kind {
                let org = o.origin.resolve(props).as_vec3();
                let half = Vec2::from(i.size.resolve(props).as_vec2()) / 2.0;
                ext.x = ext.x.max(org[0].abs() + half.x);
                ext.y = ext.y.max(org[1].abs() + half.y);
            }
        }
        if ext.x > 0.0 && ext.y > 0.0 {
            width = ext.x * 2.0;
            height = ext.y * 2.0;
        } else {
            width = opts.output_size.0 as f32;
            height = opts.output_size.1 as f32;
        }
    }
    let nearz = cam.nearz.resolve(props).as_f32();
    let farz = cam.farz.resolve(props).as_f32();
    let eye = Vec3::from(cam.eye);
    let proj = opengl::orthographic(-width / 2.0, width / 2.0, -height / 2.0, height / 2.0, nearz, farz) * Mat4::from_translation(eye);
    let lookat = look_at_mat4(eye, Vec3::from(cam.center), Vec3::from(cam.up));
    let mvp_screen = proj * lookat;

    let mut images = vec![];
    let mut particles = vec![];
    let mut order = vec![];
    for idx in render_order(&scene.objects) {
        let o = &scene.objects[idx];
        if opts.only_object.is_some_and(|id| id != o.id) || opts.skip_objects.contains(&o.id) {
            continue;
        }
        match &o.kind {
            ObjectKind::Image(img) => {
                if let Some(p) = plan_image(&scene.objects, o, img, tex, opts, width, height, mvp_screen) {
                    images.push(p);
                    order.push(Item::Image(images.len() - 1));
                }
            }
            ObjectKind::Particle(raw) if !opts.base_only && !opts.no_particles => {
                let first = particles.len();
                for mut p in crate::particles::plan_particle(o, raw, tex, props, width, height) {
                    if let Some(l) = &mut p.link {
                        l.0 += first; // parent index: relative to the object's list -> absolute
                    }
                    particles.push(p);
                    order.push(Item::Particle(particles.len() - 1));
                }
            }
            _ => {}
        }
    }

    ScenePlan {
        width: width as u32,
        height: height as u32,
        clear: scene.clear.resolve(props).as_vec3(),
        ambient: scene.ambient.resolve(props).as_vec3(),
        skylight: scene.skylight.resolve(props).as_vec3(),
        images,
        particles,
        order,
        view_projection: mvp_screen,
    }
}

/// A pass before its target and input are decided.
struct RawPass {
    shader: String,
    combos: BTreeMap<String, i32>,
    textures: BTreeMap<i32, String>,
    binds: BTreeMap<i32, String>,
    constants: BTreeMap<String, Setting>,
    target: Option<String>,
    blending: Blending,
    cullmode: Culling,
    effect: Option<usize>,
}

fn fbo_size(size: Vec2) -> (u32, u32) {
    (size.x.max(1.0) as u32, size.y.max(1.0) as u32)
}

/// The passes of an image in draw order: its own material, then those of its visible effects (with the script-toggled
/// ones in `hidden` left out; bit k = `toggles[k]`), then the colour blend mode's compat pass. Also the FBOs the shown
/// effects declare.
fn raw_passes(
    img: &Image,
    opts: &PlanOptions,
    toggles: &[usize],
    hidden: u32,
    size: Vec2,
    texture_flags: u32,
) -> (Vec<RawPass>, Vec<(usize, FboPlan)>) {
    let props = opts.props;
    let mut effect_fbos = vec![];
    let mut raw: Vec<RawPass> = vec![];
    for p in &img.model.material.passes {
        raw.push(RawPass {
            shader: p.shader.clone(),
            combos: p.combos.clone(),
            textures: pass_textures(p),
            binds: BTreeMap::new(),
            constants: p.constants.clone(),
            target: None,
            blending: p.blending,
            cullmode: p.cullmode,
            effect: None,
        });
    }
    if opts.base_only {
        return (raw, effect_fbos);
    }
    for (effect_index, image_effect) in img.effects.iter().enumerate() {
        let shown = match toggles.iter().position(|t| *t == effect_index) {
            Some(k) => hidden & (1 << k) == 0,
            None => image_effect.visible.resolve(props).as_bool(),
        };
        if opts.skip_effects.contains(&image_effect.id) || !shown {
            continue;
        }
        for f in &image_effect.effect.fbos {
            let (width, height) = fbo_size(Vec2::new(size.x / f.scale, size.y / f.scale));
            effect_fbos.push((effect_index, FboPlan { name: f.name.clone(), width, height, flags: texture_flags }));
        }
        let mut overrides = image_effect.overrides.iter();
        for effect_pass in &image_effect.effect.passes {
            match &effect_pass.material {
                None => {
                    let (Some(PassCommand::Copy), Some(source), Some(target)) =
                        (effect_pass.command, effect_pass.source.as_ref(), effect_pass.target.as_ref())
                    else {
                        continue;
                    };
                    raw.push(RawPass {
                        shader: "commands/copy".into(),
                        combos: BTreeMap::new(),
                        textures: BTreeMap::from([(0, source.clone())]),
                        binds: BTreeMap::new(),
                        constants: BTreeMap::new(),
                        target: Some(target.clone()),
                        blending: Blending::Normal,
                        cullmode: Culling::Disable,
                        effect: Some(effect_index),
                    });
                }
                Some(material) => {
                    for p in &material.passes {
                        // every material pass of the effect pass gets the same override
                        let over = overrides.clone().next();
                        let mut combos = p.combos.clone();
                        let mut textures = pass_textures(p);
                        let mut constants = p.constants.clone();
                        if let Some(over) = over {
                            combos.extend(over.combos.iter().map(|(k, v)| (k.clone(), *v)));
                            textures.extend(over.textures.iter().chain(&over.usertextures).map(|(k, v)| (*k, v.clone())));
                            constants.extend(over.constants.iter().map(|(k, v)| (k.clone(), v.clone())));
                        }
                        raw.push(RawPass {
                            shader: p.shader.clone(),
                            combos,
                            textures,
                            binds: effect_pass.binds.clone(),
                            constants,
                            target: effect_pass.target.clone(),
                            blending: p.blending,
                            cullmode: p.cullmode,
                            effect: Some(effect_index),
                        });
                    }
                    overrides.next();
                }
            }
        }
    }
    // image color blend mode (compat pass), e.g. colorBlendMode > 0
    let blend_mode = img.color_blend_mode.resolve(props).as_f32() as i32;
    if blend_mode > 0 {
        raw.push(RawPass {
            shader: "genericimage3".into(),
            combos: BTreeMap::from([("BLENDMODE".to_string(), blend_mode)]),
            textures: BTreeMap::new(),
            binds: BTreeMap::new(),
            constants: BTreeMap::new(),
            target: None,
            blending: Blending::Normal,
            cullmode: Culling::Disable,
            effect: None,
        });
    }
    (raw, effect_fbos)
}

/// What the passes of an image render to and read from.
struct TargetLinks<'a> {
    /// The two composite buffers the passes ping-pong between.
    composite_a: &'a str,
    composite_b: &'a str,
    image_fbos: &'a [FboPlan],
    effect_fbos: &'a [(usize, FboPlan)],
    /// What the first pass reads.
    base_texture: String,
    /// The last pass draws into the scene (an invisible image's does not).
    visible: bool,
}

/// Decide the target and input of every pass, as `CImage::setupPasses`: passes ping-pong between the composite
/// buffers, a pass with a (known) target of its own writes there and the next one reads it, and the last one draws into
/// the scene.
fn link_passes(mut raw: Vec<RawPass>, links: &TargetLinks) -> Vec<PassPlan> {
    // the last pass has the first one's blending, the first one overwrites
    if raw.len() > 1 {
        let first = raw[0].blending;
        let last = raw.len() - 1;
        raw[last].blending = first;
        raw[0].blending = Blending::Normal;
    }
    let mut main = links.composite_a.to_string();
    let mut sub = links.composite_b.to_string();
    let mut draw_to = main.clone();
    let mut as_input = links.base_texture.clone();
    let mut in_target_seq = false;
    let mut effect_input: Option<String> = None;
    let mut passes = vec![];
    let count = raw.len();
    for (i, r) in raw.into_iter().enumerate() {
        let first = i == 0;
        let last = i + 1 == count;
        let prev_draw_to = draw_to.clone();
        let mut space = if first { Space::Copy } else { Space::Pass };
        let mut writes_to_target = false;
        if let Some(t) = &r.target {
            // resolve target in the effect scope; unresolved targets are ignored (as upstream)
            let known = r.effect.is_some_and(|ei| links.effect_fbos.iter().any(|(e, f)| *e == ei && &f.name == t))
                || links.image_fbos.iter().any(|f| &f.name == t)
                || t == "_rt_FullFrameBuffer";
            if known {
                if !in_target_seq {
                    effect_input = Some(as_input.clone());
                    in_target_seq = true;
                }
                draw_to = t.clone();
                writes_to_target = true;
            }
        }
        if !writes_to_target && last && links.visible {
            space = Space::Screen;
            draw_to = "_rt_FullFrameBuffer".to_string();
        }
        passes.push(PassPlan {
            shader: r.shader,
            combos: r.combos,
            textures: r.textures,
            binds: r.binds,
            constants: r.constants,
            blending: r.blending,
            cullmode: r.cullmode,
            space,
            draw_to: draw_to.clone(),
            input: as_input.clone(),
            previous: if in_target_seq { effect_input.clone() } else { None },
            effect: r.effect,
            is_last: last,
        });
        if writes_to_target {
            as_input = draw_to.clone();
            draw_to = prev_draw_to;
        } else {
            draw_to = sub.clone();
            as_input = main.clone();
            std::mem::swap(&mut main, &mut sub);
            in_target_seq = false;
            effect_input = None;
        }
    }
    passes
}

#[allow(clippy::too_many_arguments)]
fn plan_image(
    objs: &[Object],
    o: &Object,
    img: &Image,
    tex: &mut TextureStore,
    opts: &PlanOptions,
    sw: f32,
    sh: f32,
    mvp_screen: Mat4,
) -> Option<ImagePlan> {
    let props = opts.props;
    let model = &img.model;

    // Passthrough images without any visible effect do nothing.
    if model.passthrough && (img.effects.is_empty() || img.effects.iter().all(|e| !e.visible.resolve(props).as_bool())) {
        return None;
    }

    let xf = resolve_xf(objs, o, props, &XfOverrides::new());

    let first_pass = model.material.passes.first()?;
    let base_texture = first_pass.textures.values().next().cloned();
    let tinfo = base_texture.as_ref().filter(|n| !is_rt(n)).and_then(|n| tex.info(n));

    let mut size = Vec2::from(img.size.resolve(props).as_vec2());
    if tinfo.is_none() && model.solidlayer && size == Vec2::ZERO {
        size = Vec2::new(sw, sh);
    }
    if size.x == 0.0 || size.y == 0.0 {
        if let Some(t) = &tinfo {
            size = Vec2::new(t.real.0 as f32, t.real.1 as f32);
        } else if let (Some(wd), Some(ht)) = (model.width, model.height) {
            size = Vec2::new(wd as f32, ht as f32);
        }
    }
    if model.fullscreen {
        size = Vec2::new(sw, sh);
    }

    // scene-space rectangle, as CImage::updateScenePosition
    let placement = Placement { size, alignment: img.alignment.clone(), fullscreen: model.fullscreen, sw, sh, view: mvp_screen };
    let (scene_pos, mvp_screen) = placement.place(&xf);
    // opposite corners of the quad in scene space
    let (scene_x0, scene_y0, scene_x1, scene_y1) = (scene_pos[0][0], scene_pos[0][1], scene_pos[2][0], scene_pos[1][1]);

    // texture coordinate extent for padded (non power-of-two) textures
    let (mut uw, mut uh) = (1.0f32, 1.0f32);
    if let Some(t) = &tinfo {
        if !t.animated && (t.tex.0 != t.real.0 || t.tex.1 != t.real.1) {
            uw = t.real.0 as f32 / t.tex.0 as f32;
            uh = t.real.1 as f32 / t.tex.1 as f32;
        }
    }
    // the rectangle the first pass draws: the image's own size, or for passthrough images where it lands on the scene
    let (mut x0, mut y0, mut x1, mut y1) = (0.0, 0.0, size.x, size.y);
    if model.passthrough {
        uw = 1.0;
        uh = 1.0;
        (x0, y0, x1, y1) = (scene_x0, scene_y1, scene_x1, scene_y0);
        if model.fullscreen {
            (x0, y0, x1, y1) = (-1.0, -1.0, 1.0, 1.0);
        }
    }
    let copy_uv = [[0.0, uh], [0.0, 0.0], [uw, uh], [uw, uh], [0.0, 0.0], [uw, 0.0]];
    let copy_pos = [[x0, y1, 0.0], [x0, y0, 0.0], [x1, y1, 0.0], [x1, y1, 0.0], [x0, y0, 0.0], [x1, y0, 0.0]];

    let texture_flags = tinfo.as_ref().map(|t| t.flags).unwrap_or(0);
    let mvp_copy = if model.passthrough { mvp_screen } else { opengl::orthographic(0.0, size.x, 0.0, size.y, -1.0, 1.0) };

    let composite_a = format!("_rt_imageLayerComposite_{}_a", o.id);
    let composite_b = format!("_rt_imageLayerComposite_{}_b", o.id);
    let (fbo_width, fbo_height) = fbo_size(size);
    let fbos = vec![
        FboPlan { name: composite_a.clone(), width: fbo_width, height: fbo_height, flags: texture_flags },
        FboPlan { name: composite_b.clone(), width: fbo_width, height: fbo_height, flags: texture_flags },
    ];
    // Effects whose `visible` is script-driven can be switched at run time: a variant of the pass list is planned for
    // every combination, and the renderer swaps between them. Their FBOs are all kept (see `effect_fbos` below), so
    // effects with FBOs and targets switch like plain ones. Past `MAX_TOGGLES` per image the rest stay as authored.
    let mut toggles: Vec<usize> = img
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.visible.script.is_some() && !opts.skip_effects.contains(&e.id))
        .map(|(i, _)| i)
        .collect();
    if toggles.len() > MAX_TOGGLES {
        log::warn!("object {}: {} effects are switched by scripts, only the first {MAX_TOGGLES} can be", o.id, toggles.len());
        toggles.truncate(MAX_TOGGLES);
    }
    let img_visible = img.visible.resolve(props).as_bool() || img.visible.script.is_some();
    let assemble = |hidden: u32| -> (Vec<PassPlan>, Vec<(usize, FboPlan)>) {
        let (raw, effect_fbos) = raw_passes(img, opts, &toggles, hidden, size, texture_flags);
        let links = TargetLinks {
            composite_a: &composite_a,
            composite_b: &composite_b,
            image_fbos: &fbos,
            effect_fbos: &effect_fbos,
            base_texture: base_texture.clone().unwrap_or_default(),
            visible: img_visible,
        };
        (link_passes(raw, &links), effect_fbos)
    };
    let default_hidden =
        toggles.iter().enumerate().filter(|(_, ei)| !img.effects[**ei].visible.resolve(props).as_bool()).fold(0u32, |m, (k, _)| m | 1 << k);
    let (passes, mut effect_fbos) = assemble(default_hidden);
    if default_hidden != 0 {
        // every variant finds its FBOs: keep those of the effects that start hidden too
        effect_fbos = assemble(0).1;
    }
    let variants: Vec<(u32, Vec<PassPlan>)> = if toggles.is_empty() {
        vec![]
    } else {
        (0..1u32 << toggles.len()).filter(|m| *m != default_hidden).map(|m| (m, assemble(m).0)).collect()
    };

    Some(ImagePlan {
        id: o.id,
        name: o.name.clone(),
        size,
        geometry: Geometry { scene_pos, copy_pos, copy_uv },
        base_texture,
        passes,
        toggles,
        default_hidden,
        variants,
        effect_ids: img.effects.iter().map(|e| e.id).collect(),
        fbos,
        effect_fbos,
        mvp_screen,
        mvp_copy,
        brightness: img.brightness.resolve(props).as_f32(),
        alpha: img.alpha.resolve(props).as_f32(),
        color: img.color.resolve(props).as_vec3(),
        passthrough: model.passthrough,
        puppet: model.puppet.as_ref().and_then(|f| {
            let bytes = tex.vfs().read(f).ok()?;
            crate::puppet::parse(&bytes).map_err(|e| log::warn!("puppet {f}: {e}")).ok().map(std::rc::Rc::new)
        }),
        placement,
        hidden_initially: img.visible.script.is_some() && !img.visible.resolve(props).as_bool(),
        layers: parse_layers(&img.animation_layers),
        parent: o.parent,
        attachment: o.attachment.clone(),
        parallax_depth: Vec2::from(img.parallax_depth.resolve(props).as_vec2()),
    })
}
