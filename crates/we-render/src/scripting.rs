//! Scene scripts that drive object properties (origin/scale/angles/visible/alpha/color), plus the
//! cursor feed they react to. The JS side lives in `we-script`; this module mirrors the scene's
//! layers into it, runs a tick per frame and applies the changed properties to the prepared
//! images.

use super::*;
use glam::Vec3;
use we_scene::{Object, ObjectKind, Setting, Value};
use we_script::{AnimCommand, CursorEvent, CursorKind, LayerInit, SceneScripts, SoundCommand};

/// Playback of a shader constant's keyframe animation, driven by `getAnimation().play()` and friends.
#[derive(Default)]
pub(crate) struct AnimPlayer {
    since: Option<f32>,
    held: f32,
}

impl AnimPlayer {
    pub(crate) fn elapsed(&self, now: f32) -> f32 {
        self.held + self.since.map_or(0.0, |s| (now - s).max(0.0))
    }

    fn command(&mut self, c: AnimCommand, now: f32) {
        match c {
            AnimCommand::Play => {
                self.since.get_or_insert(now);
            }
            AnimCommand::Pause => {
                self.held = self.elapsed(now);
                self.since = None;
            }
            AnimCommand::Stop => *self = Self::default(),
        }
    }
}

/// A constant's value as the numbers a script sees (one for a scalar, the components of a vector).
fn script_parts(v: &Value) -> Vec<f64> {
    match v {
        Value::Bool(b) => vec![*b as u8 as f64],
        Value::Int(i) => vec![*i as f64],
        Value::Float(f) => vec![*f as f64],
        Value::Vec2(a) => a.iter().map(|x| *x as f64).collect(),
        Value::Vec3(a) => a.iter().map(|x| *x as f64).collect(),
        Value::Vec4(a) => a.iter().map(|x| *x as f64).collect(),
        Value::Str(_) | Value::Null => vec![],
    }
}

/// What a script returned for a constant, as a value of the constant's own type (`None`: not a number type, or too
/// few components).
pub(crate) fn scripted_value(like: &Value, parts: &[f64]) -> Option<Value> {
    let at = |i: usize| parts.get(i).map(|x| *x as f32);
    Some(match like {
        Value::Bool(_) => Value::Bool(at(0)? != 0.0),
        Value::Int(_) => Value::Int(at(0)?.round() as i32),
        Value::Float(_) => Value::Float(at(0)?),
        Value::Vec2(_) => Value::Vec2([at(0)?, at(1)?]),
        Value::Vec3(_) => Value::Vec3([at(0)?, at(1)?, at(2)?]),
        Value::Vec4(_) => Value::Vec4([at(0)?, at(1)?, at(2)?, at(3)?]),
        Value::Str(_) | Value::Null => return None,
    })
}

pub(crate) struct ScriptState {
    scripts: SceneScripts,
    objs: Vec<Object>,
    index: HashMap<i32, usize>,
    over: XfOverrides,
    events: Vec<CursorEvent>,
    cursor_world: [f64; 2],
    cursor_screen: [f64; 2],
    out: (u32, u32),
    /// Scene texture UV window shown by the output: (u0, u1, v_top, v_bottom).
    uv: [f32; 4],
    scene: (f32, f32),
    logged: usize,
    /// Where `localStorage` is kept between runs, and the latest contents not yet written.
    storage: Option<std::path::PathBuf>,
    pending: Option<String>,
    last_write: std::time::Instant,
    /// Some script reacts to media events.
    pub(crate) wants_media: bool,
}

impl ScriptState {
    pub(crate) fn wants_audio(&self) -> bool {
        self.scripts.wants_audio()
    }
}

fn script_overrides(s: &Setting, props: &Properties) -> String {
    let mut m = serde_json::Map::new();
    if let Some(serde_json::Value::Object(sp)) = &s.script_props {
        for (k, v) in sp {
            m.insert(k.clone(), text::json_of(&Setting::parse(v, props, false).resolve(props)));
        }
    }
    serde_json::Value::Object(m).to_string()
}

fn vec3_of(v: Value) -> [f64; 3] {
    let a = v.as_vec3();
    [a[0] as f64, a[1] as f64, a[2] as f64]
}

impl ScriptState {
    pub(crate) fn new(
        scene: &we_scene::Scene,
        plan: &ScenePlan,
        props: &Properties,
        out: (u32, u32),
        storage: Option<std::path::PathBuf>,
    ) -> Option<Self> {
        let scripted = |o: &Object| {
            let img = match &o.kind {
                ObjectKind::Image(i) => Some(i),
                _ => None,
            };
            let fx = img.is_some_and(|i| {
                i.effects
                    .iter()
                    .any(|e| e.visible.script.is_some() || e.overrides.iter().any(|p| p.constants.values().any(|c| c.script.is_some())))
            });
            fx || o.origin.script.is_some()
                || o.scale.script.is_some()
                || o.angles.script.is_some()
                || o.visible.script.is_some()
                || img.is_some_and(|i| i.alpha.script.is_some() || i.color.script.is_some())
        };
        if !scene.objects.iter().any(scripted) {
            return None;
        }
        let layers: Vec<LayerInit> = scene
            .objects
            .iter()
            .map(|o| {
                let sound = match &o.kind {
                    ObjectKind::Sound(snd) => Some((!snd.start_silent, snd.volume.resolve(props).as_f32() as f64)),
                    _ => None,
                };
                let (size, alpha, color) = match &o.kind {
                    ObjectKind::Image(i) => {
                        let size =
                            plan.images.iter().find(|p| p.id == o.id).map(|p| [p.size.x as f64, p.size.y as f64]).unwrap_or_else(|| {
                                let s = i.size.resolve(props).as_vec2();
                                [s[0] as f64, s[1] as f64]
                            });
                        (size, i.alpha.resolve(props).as_f32() as f64, vec3_of(i.color.resolve(props)))
                    }
                    _ => ([0.0; 2], 1.0, [1.0; 3]),
                };
                let (scale, angles) = match &o.kind {
                    ObjectKind::Image(i) => (i.scale.resolve(props), i.angles.resolve(props)),
                    _ => (o.scale.resolve(props), o.angles.resolve(props)),
                };
                LayerInit {
                    id: o.id,
                    name: o.name.clone(),
                    parent: o.parent,
                    origin: vec3_of(o.origin.resolve(props)),
                    scale: vec3_of(scale),
                    angles: vec3_of(angles),
                    size,
                    visible: o.visible.resolve(props).as_bool(),
                    alpha,
                    color,
                    sound,
                }
            })
            .collect();
        // effects with scripts are layers of their own (`thisObject` in an effect's `visible` script)
        let mut layers = layers;
        for o in &scene.objects {
            let ObjectKind::Image(i) = &o.kind else { continue };
            for e in &i.effects {
                let scripted = e.visible.script.is_some() || e.overrides.iter().any(|p| p.constants.values().any(|c| c.script.is_some()));
                if scripted && !layers.iter().any(|l| l.id == e.id) {
                    layers.push(LayerInit {
                        id: e.id,
                        name: e.name.clone(),
                        parent: Some(o.id),
                        origin: [0.0; 3],
                        scale: [1.0; 3],
                        angles: [0.0; 3],
                        size: [0.0; 2],
                        visible: e.visible.resolve(props).as_bool(),
                        alpha: 1.0,
                        color: [1.0; 3],
                        sound: None,
                    });
                }
            }
        }
        let mut scripts = match SceneScripts::new(&layers, (out.0 as f32, out.1 as f32)) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("scene scripts: {e}");
                return None;
            }
        };
        // saved before any script runs, so top-level code and `init` already see it
        if let Some(text) = storage.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            if let Err(e) = scripts.load_storage(&text) {
                log::warn!("localStorage: ignoring unreadable saved state: {e}");
            }
        }
        for o in &scene.objects {
            let mut bound: Vec<(&str, &Setting)> =
                vec![("origin", &o.origin), ("scale", &o.scale), ("angles", &o.angles), ("visible", &o.visible)];
            if let ObjectKind::Image(i) = &o.kind {
                bound.push(("alpha", &i.alpha));
                bound.push(("color", &i.color));
            }
            for (prop, s) in bound {
                let Some(src) = s.script.as_deref().filter(|x| !x.trim().is_empty()) else { continue };
                let label = format!("{} ({}).{prop}", o.name, o.id);
                if let Err(e) = scripts.add(o.id, prop, src, &script_overrides(s, props), &label) {
                    log::warn!("script {label}: {e}");
                }
            }
        }
        for o in &scene.objects {
            let ObjectKind::Image(i) = &o.kind else { continue };
            for e in &i.effects {
                let mut bound: Vec<(&str, &Setting)> = vec![("visible", &e.visible)];
                bound.extend(e.overrides.iter().flat_map(|p| p.constants.iter().map(|(k, v)| (k.as_str(), v))));
                for (prop, s) in bound {
                    let Some(src) = s.script.as_deref().filter(|x| !x.trim().is_empty()) else { continue };
                    let label = format!("{} ({}).{prop}", e.name, e.id);
                    let added = if prop == "visible" {
                        scripts.add(e.id, prop, src, &script_overrides(s, props), &label)
                    } else {
                        scripts.add_constant(e.id, prop, src, &script_overrides(s, props), &label, &script_parts(&s.resolve(props)))
                    };
                    if let Err(err) = added {
                        log::warn!("script {label}: {err}");
                    }
                }
            }
        }
        if scripts.is_empty() {
            return None;
        }
        let wants_media = scripts.wants_media();
        let user: serde_json::Map<String, serde_json::Value> = props.iter().map(|(k, v)| (k.clone(), text::json_of(v))).collect();
        if let Err(e) = scripts.user_properties(&serde_json::Value::Object(user).to_string()) {
            log::warn!("scripts: applyUserProperties: {e}");
        }
        let index = scene.objects.iter().enumerate().map(|(i, o)| (o.id, i)).collect();
        Some(Self {
            scripts,
            objs: scene.objects.clone(),
            index,
            over: XfOverrides::new(),
            events: vec![],
            // until a real pointer shows up, scripts see the cursor in the middle of the scene
            cursor_world: [plan.width as f64 / 2.0, plan.height as f64 / 2.0],
            cursor_screen: [out.0 as f64 / 2.0, out.1 as f64 / 2.0],
            out,
            uv: [0.0, 1.0, 0.0, 1.0],
            scene: (plan.width as f32, plan.height as f32),
            logged: 0,
            storage,
            pending: None,
            last_write: std::time::Instant::now(),
            wants_media,
        })
    }

    /// Write the pending `localStorage` (atomically). Throttled by the caller; always called on drop.
    fn flush(&mut self) {
        if let Ok(Some(j)) = self.scripts.take_storage() {
            self.pending = Some(j);
        }
        let (Some(path), Some(json)) = (self.storage.as_ref(), self.pending.take()) else { return };
        let tmp = path.with_extension("tmp");
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&tmp, &json))
            .and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = written {
            log::warn!("localStorage: cannot save {}: {e}", path.display());
        }
        self.last_write = std::time::Instant::now();
    }
}

impl Drop for ScriptState {
    fn drop(&mut self) {
        self.flush();
    }
}

impl ScriptState {
    fn to_world(&self, x: f64, y: f64) -> [f64; 2] {
        let (w, h) = (self.out.0.max(1) as f64, self.out.1.max(1) as f64);
        let u = self.uv[0] as f64 + (x / w).clamp(0.0, 1.0) * (self.uv[1] - self.uv[0]) as f64;
        let v = self.uv[2] as f64 + (y / h).clamp(0.0, 1.0) * (self.uv[3] - self.uv[2]) as f64;
        [u * self.scene.0 as f64, (1.0 - v) * self.scene.1 as f64]
    }
}

impl<'c> Renderer<'c> {
    /// Tell the renderer how the scene is shown on the output (for cursor mapping and
    /// `engine.screenResolution`).
    pub fn set_output(&mut self, width: u32, height: u32, scaling: Scaling) {
        let (sw, sh) = (self.plan.width as f32, self.plan.height as f32);
        self.parallax.set_output((width, height), present_uvs(scaling, width as f32, height as f32, sw, sh));
        if let Some(s) = self.script.as_mut() {
            s.out = (width, height);
            s.uv = present_uvs(scaling, width as f32, height as f32, sw, sh);
        }
    }

    /// Feed the pointer: position in output pixels (top-left origin) and the kind of event.
    pub fn cursor_event(&mut self, kind: CursorKind, x: f64, y: f64) {
        self.parallax.pointer(x, y);
        let Some(s) = self.script.as_mut() else { return };
        let world = s.to_world(x, y);
        s.cursor_world = world;
        s.cursor_screen = [x, y];
        s.events.push(CursorEvent { kind, world, screen: [x, y] });
    }

    fn is_effect(&self, id: i32) -> bool {
        self.plan.images.iter().any(|ip| ip.effect_ids.contains(&id))
    }

    /// Show or hide a script-toggled effect: switch the image to the pass list for the new combination.
    fn set_effect_visible(&mut self, effect_id: i32, visible: bool) {
        let plan = self.plan.clone();
        for im in self.images.iter_mut() {
            let ip = &plan.images[im.plan];
            let Some(ei) = ip.effect_ids.iter().position(|e| *e == effect_id) else { continue };
            let Some(k) = ip.toggles.iter().position(|t| *t == ei) else { continue };
            let mask = if visible { im.effect_mask & !(1 << k) } else { im.effect_mask | (1 << k) };
            if let Some(variant) = im.variants.iter_mut().find(|v| v.effect_mask == mask) {
                std::mem::swap(&mut im.passes, &mut variant.passes);
                variant.effect_mask = im.effect_mask;
                im.effect_mask = mask;
            }
        }
    }

    /// Hand what scripts told their sound objects (`play()`, `stop()`, `volume = ..`) to the audio engine.
    fn apply_sound_commands(&self, scripts: &SceneScripts) {
        let cmds = scripts.take_sound_commands();
        let Some(audio) = &self.audio else { return };
        for (id, c) in cmds {
            audio.control(
                &self.audio_key,
                id,
                match c {
                    SoundCommand::Play => we_audio::Control::Play,
                    SoundCommand::Pause => we_audio::Control::Pause,
                    SoundCommand::Stop => we_audio::Control::Stop,
                    SoundCommand::Volume(v) => we_audio::Control::Volume(v),
                },
            );
        }
    }

    /// Run the scripts for `time` and apply what they changed. Cheap when nothing changed.
    pub(crate) fn run_scripts(&mut self, time: f32) {
        let Some(mut st) = self.script.take() else { return };
        let dt = (time - self.last_script_time).max(0.0) as f64;
        self.last_script_time = time;
        let events = std::mem::take(&mut st.events);
        if let Some(b) = &self.bands {
            if let Err(e) = st.scripts.set_audio(&b.left, &b.right) {
                log::warn!("scripts: {e}");
            }
        }
        if let Some(ev) = self.media_event.take() {
            if let Err(e) = st.scripts.media_event(&ev, time as f64) {
                log::warn!("scripts: media: {e}");
            }
        }
        let screen = (st.out.0 as f32, st.out.1 as f32);
        let changes = match st.scripts.tick(time as f64, dt, st.cursor_world, st.cursor_screen, screen, &events) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("scripts: {e}");
                vec![]
            }
        };
        self.apply_sound_commands(&st.scripts);
        for (id, prop, c) in st.scripts.take_anim_commands() {
            self.anims.entry((id, prop)).or_default().command(c, time);
        }
        while st.logged < st.scripts.warnings.len() {
            log::warn!("script: {}", st.scripts.warnings[st.logged]);
            st.logged += 1;
        }
        // changed localStorage is written at most every 2 s (a drag script sets it every frame)
        if st.storage.is_some() && st.last_write.elapsed() > std::time::Duration::from_secs(2) {
            st.flush();
        }
        let plan = self.plan.clone();
        let mut xf_dirty = false;
        for ch in &changes {
            let v3 = |v: &Vec<f64>| {
                Vec3::new(*v.first().unwrap_or(&0.0) as f32, *v.get(1).unwrap_or(&0.0) as f32, *v.get(2).unwrap_or(&0.0) as f32)
            };
            match ch.prop.as_str() {
                "origin" => {
                    st.over.entry(ch.id).or_default().origin = Some(v3(&ch.value));
                    xf_dirty = true;
                }
                "scale" => {
                    st.over.entry(ch.id).or_default().scale = Some(v3(&ch.value));
                    xf_dirty = true;
                }
                "angles" => {
                    st.over.entry(ch.id).or_default().angles = Some(v3(&ch.value));
                    xf_dirty = true;
                }
                "visible" | "alpha" | "color" if self.is_effect(ch.id) => {
                    if ch.prop == "visible" {
                        self.set_effect_visible(ch.id, ch.value.first().is_some_and(|v| *v != 0.0));
                    }
                }
                "visible" | "alpha" | "color" => {
                    for im in self.images.iter_mut().filter(|im| plan.images[im.plan].id == ch.id) {
                        match ch.prop.as_str() {
                            "visible" => im.hidden = ch.value.first().is_none_or(|v| *v == 0.0),
                            "alpha" => im.alpha = ch.value.first().map(|v| *v as f32),
                            _ => im.color = Some(v3(&ch.value).to_array()),
                        }
                    }
                }
                // a shader constant of an effect
                _ if self.is_effect(ch.id) => {
                    self.script_constants.insert((ch.id, ch.prop.clone()), ch.value.clone());
                }
                _ => {}
            }
        }
        if xf_dirty {
            for im in self.images.iter_mut() {
                let ip = &plan.images[im.plan];
                if ip.passthrough {
                    continue;
                }
                let Some(&oi) = st.index.get(&ip.id) else { continue };
                let xf = plan::resolve_xf(&st.objs, &st.objs[oi], &self.props, &st.over);
                let (pos, mvp) = ip.placement.place(&xf);
                if im.base_pos != pos {
                    let flat: Vec<u8> = pos.iter().flatten().flat_map(|f| f.to_le_bytes()).collect();
                    im.scene_pos.write(0, &flat);
                    im.base_pos = pos;
                }
                im.base_mvp = Some(mvp);
                im.mvp_screen = Some(mvp);
            }
        }
        self.script = Some(st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scripted_value_takes_the_type_of_its_constant() {
        assert_eq!(scripted_value(&Value::Float(0.0), &[0.5]), Some(Value::Float(0.5)));
        assert_eq!(scripted_value(&Value::Int(0), &[1.6]), Some(Value::Int(2)));
        assert_eq!(scripted_value(&Value::Bool(false), &[1.0]), Some(Value::Bool(true)));
        assert_eq!(scripted_value(&Value::Vec3([0.0; 3]), &[1.0, 2.0, 3.0]), Some(Value::Vec3([1.0, 2.0, 3.0])));
        // a vector constant needs all its components; text constants are left alone
        assert_eq!(scripted_value(&Value::Vec2([0.0; 2]), &[1.0]), None);
        assert_eq!(scripted_value(&Value::Str("x".into()), &[1.0]), None);
        assert_eq!(script_parts(&Value::Vec2([1.0, 2.0])), vec![1.0, 2.0]);
    }
}
