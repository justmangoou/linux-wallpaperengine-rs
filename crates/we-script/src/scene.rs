//! Scripts bound to scene-object properties (`origin`, `scale`, `angles`, `visible`, `alpha`,
//! `color`). One QuickJS context hosts every script so they can see each other's layers
//! (`thisScene.getLayer(..)`); the host mirrors the layer state in and out around each tick.

use crate::{js_err, Error, Result, PRELUDE};
use rquickjs::function::IntoArgs;
use rquickjs::{Context, Ctx, FromJs, Function, Module, Runtime};

#[derive(Debug, Clone)]
pub struct LayerInit {
    pub id: i32,
    pub name: String,
    pub parent: Option<i32>,
    pub origin: [f64; 3],
    pub scale: [f64; 3],
    pub angles: [f64; 3],
    pub size: [f64; 2],
    pub visible: bool,
    pub alpha: f64,
    pub color: [f64; 3],
    /// A sound object: (playing at start, volume).
    pub sound: Option<(bool, f64)>,
}

/// What a script asked a sound object to do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SoundCommand {
    Play,
    Pause,
    Stop,
    Volume(f32),
}

/// What a script asked a shader constant's keyframe animation to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimCommand {
    Play,
    Pause,
    Stop,
}

/// What the media players report, as scripts get it (`mediaPropertiesChanged` and friends).
#[derive(Debug, Clone, Default)]
pub struct MediaEvent {
    /// State, title, artist or album changed (or this is the first report).
    pub metadata: bool,
    /// The cover changed (or this is the first report).
    pub thumbnail: bool,
    pub has_thumbnail: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 0 stopped, 1 playing, 2 paused.
    pub state: u8,
    pub position: f64,
    pub duration: f64,
}

/// A property a script changed during a tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub id: i32,
    pub prop: String,
    /// Vec3 for origin/scale/angles/color, one number for alpha, 0/1 for visible.
    pub value: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorKind {
    Move,
    Down,
    Up,
}

#[derive(Debug, Clone, Copy)]
pub struct CursorEvent {
    pub kind: CursorKind,
    /// Scene coordinates (y up).
    pub world: [f64; 2],
    /// Output pixels.
    pub screen: [f64; 2],
}

pub struct SceneScripts {
    _rt: Runtime,
    ctx: Context,
    count: usize,
    pub warnings: Vec<String>,
}

fn json_f(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "0".into()
    }
}

/// Call the function `name` of the script prelude.
fn call_prelude<'js, A: IntoArgs<'js>, R: FromJs<'js>>(ctx: &Ctx<'js>, name: &str, args: A) -> Result<R> {
    let function: Function = ctx.globals().get(name).map_err(|e| js_err(ctx, e))?;
    function.call(args).map_err(|e| js_err(ctx, e))
}

impl SceneScripts {
    /// Does the prelude function `name` (a "does any script ...?" question) answer yes?
    fn asks(&self, name: &str) -> bool {
        self.ctx.with(|ctx| call_prelude::<_, bool>(&ctx, name, ()).unwrap_or(false))
    }

    /// The commands a script queued, as the JSON array the prelude function `name` hands over (and empties).
    fn take_commands(&self, name: &str) -> Vec<serde_json::Value> {
        let json: String = self.ctx.with(|ctx| call_prelude(&ctx, name, ()).unwrap_or_default());
        match serde_json::from_str(&json) {
            Ok(serde_json::Value::Array(list)) => list,
            _ => vec![],
        }
    }

    pub fn new(layers: &[LayerInit], screen: (f32, f32)) -> Result<Self> {
        let rt = Runtime::new().map_err(|e| Error::Js(e.to_string()))?;
        let ctx = Context::full(&rt).map_err(|e| Error::Js(e.to_string()))?;
        ctx.with(|ctx| -> Result<()> {
            ctx.eval::<(), _>(PRELUDE).map_err(|e| js_err(&ctx, e))?;
            ctx.eval::<(), _>(format!("engine.screenResolution = new Vec2({}, {}); engine.canvasSize = new Vec2({}, {});", screen.0, screen.1, screen.0, screen.1))
                .map_err(|e| js_err(&ctx, e))?;
            for l in layers {
                let j = format!(
                    "__addLayer({{id:{},name:{},parent:{},origin:[{},{},{}],scale:[{},{},{}],angles:[{},{},{}],size:[{},{}],visible:{},alpha:{},color:[{},{},{}],sound:{}}});",
                    l.id,
                    serde_json::to_string(&l.name).unwrap_or_else(|_| "\"\"".into()),
                    l.parent.map(|p| p.to_string()).unwrap_or_else(|| "null".into()),
                    json_f(l.origin[0]), json_f(l.origin[1]), json_f(l.origin[2]),
                    json_f(l.scale[0]), json_f(l.scale[1]), json_f(l.scale[2]),
                    json_f(l.angles[0]), json_f(l.angles[1]), json_f(l.angles[2]),
                    json_f(l.size[0]), json_f(l.size[1]),
                    l.visible, json_f(l.alpha),
                    json_f(l.color[0]), json_f(l.color[1]), json_f(l.color[2]),
                    l.sound.map_or_else(|| "null".into(), |(p, v)| format!("{{playing:{p},volume:{}}}", json_f(v))),
                );
                ctx.eval::<(), _>(j).map_err(|e| js_err(&ctx, e))?;
            }
            Ok(())
        })?;
        Ok(Self { _rt: rt, ctx, count: 0, warnings: vec![] })
    }

    /// Load a script module and bind it to `layer.prop`; runs its `init(value)`.
    /// `overrides_json` maps script-property names to their (resolved) values.
    pub fn add(&mut self, layer: i32, prop: &str, source: &str, overrides_json: &str, label: &str) -> Result<()> {
        self.add_with(layer, prop, source, overrides_json, label, None)
    }

    /// Register a script bound to a shader constant of an effect. `initial` is the constant's value as the scene
    /// authored it (one number, or the components of a vector); `update(value)` runs every frame and what it returns
    /// comes back from [`SceneScripts::tick`] as a [`Change`] whenever it differs from the last value.
    pub fn add_constant(&mut self, layer: i32, prop: &str, source: &str, overrides_json: &str, label: &str, initial: &[f64]) -> Result<()> {
        self.add_with(layer, prop, source, overrides_json, label, Some(initial))
    }

    fn add_with(&mut self, layer: i32, prop: &str, source: &str, overrides_json: &str, label: &str, initial: Option<&[f64]>) -> Result<()> {
        let n = self.count;
        self.count += 1;
        self.ctx.with(|ctx| -> Result<()> {
            ctx.eval::<(), _>(format!("globalThis.__overrides = {overrides_json};")).map_err(|e| js_err(&ctx, e))?;
            let initial_json = initial.map_or("null".to_string(), |v| serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
            ctx.eval::<(), _>(format!("globalThis.__initial = {initial_json};")).map_err(|e| js_err(&ctx, e))?;
            let prop_json = serde_json::to_string(prop).unwrap_or_else(|_| "\"\"".into());
            let source = format!("const thisObject = __scriptLayer({layer}, {prop_json}), thisLayer = thisObject;\n{source}");
            let m = Module::declare(ctx.clone(), format!("script{n}"), source).map_err(|e| js_err(&ctx, e))?;
            let (m, p) = m.eval().map_err(|e| js_err(&ctx, e))?;
            p.finish::<()>().map_err(|e| js_err(&ctx, e))?;
            let ns = m.namespace().map_err(|e| js_err(&ctx, e))?;
            let f: Function = ctx.globals().get("__addScript").map_err(|e| js_err(&ctx, e))?;
            f.call::<_, ()>((layer, prop, ns, label)).map_err(|e| js_err(&ctx, e))?;
            ctx.eval::<(), _>("globalThis.__overrides = {}; globalThis.__initial = null;").map_err(|e| js_err(&ctx, e))?;
            Ok(())
        })
    }

    /// Call `applyUserProperties(changed)` on every script. `changed_json` is a JSON object.
    pub fn user_properties(&self, changed_json: &str) -> Result<()> {
        self.ctx.with(|ctx| call_prelude(&ctx, "__userProps", (changed_json,)))
    }

    /// Did any script ask for audio buffers (`engine.registerAudioBuffers`)?
    pub fn wants_audio(&self) -> bool {
        self.asks("__audioWanted")
    }

    /// Fill the registered audio buffers from the 64-band spectrum of both channels.
    pub fn set_audio(&self, left: &[f32], right: &[f32]) -> Result<()> {
        self.ctx.with(|ctx| call_prelude(&ctx, "__audioSet", (left.to_vec(), right.to_vec())))
    }

    /// Commands scripts gave to sound objects since the last call: (object id, command).
    pub fn take_sound_commands(&self) -> Vec<(i32, SoundCommand)> {
        self.take_commands("__soundCmds")
            .iter()
            .filter_map(|c| {
                let id = c.get(0)?.as_i64()? as i32;
                let volume = c.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let cmd = match c.get(1)?.as_str()? {
                    "play" => SoundCommand::Play,
                    "pause" => SoundCommand::Pause,
                    "stop" => SoundCommand::Stop,
                    "volume" => SoundCommand::Volume(volume),
                    _ => return None,
                };
                Some((id, cmd))
            })
            .collect()
    }

    /// Does any script react to media events?
    pub fn wants_media(&self) -> bool {
        self.asks("__mediaWanted")
    }

    /// Deliver a media report to the scripts that listen for it.
    pub fn media_event(&self, e: &MediaEvent, runtime: f64) -> Result<()> {
        let json = serde_json::json!({
            "metadata": e.metadata, "thumbnail": e.thumbnail, "hasThumbnail": e.has_thumbnail, "title": e.title,
            "artist": e.artist, "album": e.album, "state": e.state, "position": e.position, "duration": e.duration, "rt": runtime,
        })
        .to_string();
        self.ctx.with(|ctx| call_prelude(&ctx, "__media", (json,)))
    }

    /// Commands scripts gave to constant animations since the last call: (layer id, constant, command).
    pub fn take_anim_commands(&self) -> Vec<(i32, String, AnimCommand)> {
        self.take_commands("__animCmds")
            .iter()
            .filter_map(|c| {
                let cmd = match c.get(2)?.as_str()? {
                    "play" => AnimCommand::Play,
                    "pause" => AnimCommand::Pause,
                    "stop" => AnimCommand::Stop,
                    _ => return None,
                };
                Some((c.get(0)?.as_i64()? as i32, c.get(1)?.as_str()?.to_string(), cmd))
            })
            .collect()
    }

    /// Restore `localStorage` from a JSON object saved earlier.
    pub fn load_storage(&self, json: &str) -> Result<()> {
        self.ctx.with(|ctx| call_prelude(&ctx, "__lsLoad", (json,)))
    }

    /// The `localStorage` contents as JSON if a script changed it since the last call.
    pub fn take_storage(&self) -> Result<Option<String>> {
        let out: String = self.ctx.with(|ctx| call_prelude(&ctx, "__lsDump", ()))?;
        Ok((!out.is_empty()).then_some(out))
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Run one frame of every script; returns the layer properties that changed.
    pub fn tick(
        &mut self,
        runtime: f64,
        dt: f64,
        cursor_world: [f64; 2],
        cursor_screen: [f64; 2],
        screen: (f32, f32),
        events: &[CursorEvent],
    ) -> Result<Vec<Change>> {
        // each event: kind code (0 move, 1 down, 2 up), world x/y, screen x/y
        let ev: Vec<[f64; 5]> = events
            .iter()
            .map(|e| {
                let kind = match e.kind {
                    CursorKind::Move => 0.0,
                    CursorKind::Down => 1.0,
                    CursorKind::Up => 2.0,
                };
                [kind, e.world[0], e.world[1], e.screen[0], e.screen[1]]
            })
            .collect();
        let args = serde_json::json!({
            "rt": runtime, "dt": dt, "cursor": cursor_world, "screenCursor": cursor_screen,
            "screen": [screen.0, screen.1], "events": ev,
        })
        .to_string();
        let out: String = self.ctx.with(|ctx| call_prelude(&ctx, "__tick", (args,)))?;
        let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| Error::Js(e.to_string()))?;
        let errors = v.get("errors").and_then(|e| e.as_array()).into_iter().flatten();
        self.warnings.extend(errors.filter_map(|e| e.as_str()).map(String::from));
        let mut changes = vec![];
        if let Some(arr) = v.get("changes").and_then(|c| c.as_array()) {
            for c in arr {
                let (Some(id), Some(prop), Some(val)) =
                    (c.get(0).and_then(|x| x.as_i64()), c.get(1).and_then(|x| x.as_str()), c.get(2).and_then(|x| x.as_array()))
                else {
                    continue;
                };
                changes.push(Change { id: id as i32, prop: prop.to_string(), value: val.iter().filter_map(|x| x.as_f64()).collect() });
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const CAT_EYE: &str = r#"'use strict';
export var scriptProperties = createScriptProperties()
	.addText({ name: 'parentName', label: 'Parent layer name', value: 'parentname' })
	.addSlider({ name: 'maxDistance', label: 'Max distance to parent', value: 100, min: 0, max: 1000, integer: false })
	.addSlider({ name: 'distanceScale', label: 'Mouse influence', value: 0.2, min: 0, max: 1, integer: false })
	.finish();
var parent; var initPos; var offset;
export function update(value) {
	value = parent ? parent.origin.add(offset) : initPos.copy();
	value.z = 0;
	var cursorDelta = input.cursorWorldPosition;
	cursorDelta.z = 0;
	var cursorDelta = cursorDelta.subtract(value);
	var dist = cursorDelta.length() * scriptProperties.distanceScale;
	cursorDelta = cursorDelta.normalize().multiply(Math.min(scriptProperties.maxDistance, dist));
	return value.add(cursorDelta);
}
export function init(value) {
	parent = thisScene.getLayer(scriptProperties.parentName);
	offset = parent ? value.subtract(parent.origin) : new Vec3();
	initPos = value;
	return value;
}
"#;

    fn layer(id: i32, name: &str, origin: [f64; 3]) -> LayerInit {
        LayerInit {
            id,
            name: name.into(),
            parent: None,
            origin,
            scale: [1.0; 3],
            angles: [0.0; 3],
            size: [100.0, 100.0],
            visible: true,
            alpha: 1.0,
            color: [1.0; 3],
            sound: None,
        }
    }

    fn tick(s: &mut SceneScripts, cursor: [f64; 2]) -> Vec<Change> {
        s.tick(1.0, 1.0 / 30.0, cursor, [0.0, 0.0], (1920.0, 1080.0), &[]).unwrap()
    }

    #[test]
    fn cursor_following_origin() {
        let mut s = SceneScripts::new(&[layer(1, "eye", [100.0, 100.0, 0.0])], (1920.0, 1080.0)).unwrap();
        s.add(1, "origin", CAT_EYE, r#"{"distanceScale":0.2,"maxDistance":8,"parentName":"nobody"}"#, "eye").unwrap();
        // cursor far to the right: offset is clamped to maxDistance (8) along +x
        let c = tick(&mut s, [1100.0, 100.0]);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(c.len(), 1);
        assert!((c[0].value[0] - 108.0).abs() < 1e-6 && (c[0].value[1] - 100.0).abs() < 1e-6, "{c:?}");
        // cursor close: offset = distance * 0.2
        let c = tick(&mut s, [120.0, 100.0]);
        assert!((c[0].value[0] - 104.0).abs() < 1e-6, "{c:?}");
        // unchanged input -> no change reported
        assert!(tick(&mut s, [120.0, 100.0]).is_empty());
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn follows_parent_layer() {
        let src = "export var scriptProperties = createScriptProperties().addText({name:'parentName',label:'',value:'p'}).finish();\n\
                   var parent, offset;\n\
                   export function init(v){ parent = thisScene.getLayer(scriptProperties.parentName); offset = v.subtract(parent.origin); return v; }\n\
                   export function update(v){ return parent.origin.add(offset); }";
        let mut s = SceneScripts::new(&[layer(1, "p", [10.0, 20.0, 0.0]), layer(2, "child", [15.0, 25.0, 0.0])], (1920.0, 1080.0)).unwrap();
        s.add(2, "origin", src, r#"{"parentName":"p"}"#, "child").unwrap();
        s.add(1, "origin", "export function update(v){ return new Vec3(v.x + 1, v.y, v.z); }", "{}", "p").unwrap();
        let c = tick(&mut s, [0.0, 0.0]);
        // parent moved to 11 (layer order: child updated first, then parent)
        assert!(c.iter().any(|x| x.id == 1 && x.value[0] == 11.0), "{c:?}");
        let c = tick(&mut s, [0.0, 0.0]);
        assert!(c.iter().any(|x| x.id == 2 && x.value[0] == 16.0), "{c:?}");
    }

    #[test]
    fn drag_script_moves_layer() {
        let src = "let drag=false, off;\n\
                   export function cursorDown(e){ drag=true; off = thisLayer.origin.subtract(e.worldPosition); }\n\
                   export function cursorUp(e){ drag=false; }\n\
                   export function cursorMove(e){ if (drag) thisLayer.origin = e.worldPosition.add(off); }";
        let mut s = SceneScripts::new(&[layer(5, "clock", [500.0, 500.0, 0.0])], (1920.0, 1080.0)).unwrap();
        s.add(5, "origin", src, "{}", "clock").unwrap();
        let ev = |kind, x: f64, y: f64| CursorEvent { kind, world: [x, y], screen: [x, y] };
        // a press outside the layer is ignored
        let c = s
            .tick(
                1.0,
                0.03,
                [0.0; 2],
                [0.0; 2],
                (1920.0, 1080.0),
                &[ev(CursorKind::Down, 900.0, 900.0), ev(CursorKind::Move, 950.0, 900.0)],
            )
            .unwrap();
        assert!(c.is_empty(), "{c:?}");
        let c = s
            .tick(
                1.1,
                0.03,
                [0.0; 2],
                [0.0; 2],
                (1920.0, 1080.0),
                &[ev(CursorKind::Down, 520.0, 510.0), ev(CursorKind::Move, 620.0, 560.0), ev(CursorKind::Up, 620.0, 560.0)],
            )
            .unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(&c[0].value[..2], &[600.0, 550.0]);
    }

    #[test]
    fn user_properties_reach_scripts() {
        let src =
            "let x = 1; export function applyUserProperties(p){ if (p.px != undefined) x = engine.screenResolution.x / 100 * p.px; }\n\
                   export function update(v){ return new Vec3(x, v.y, v.z); }";
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (2000.0, 1000.0)).unwrap();
        s.add(1, "origin", src, "{}", "a").unwrap();
        s.user_properties(r#"{"px": 50}"#).unwrap();
        let c = s.tick(0.0, 0.03, [0.0; 2], [0.0; 2], (2000.0, 1000.0), &[]).unwrap();
        assert_eq!(c[0].value[0], 1000.0);
    }

    #[test]
    fn local_storage_round_trips_and_reports_changes() {
        let src = "export function update(v){ const n = localStorage.get('n') || 0; localStorage.set('n', n + 1); return v; }";
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (1.0, 1.0)).unwrap();
        s.add(1, "origin", src, "{}", "a").unwrap();
        s.load_storage(r#"{"n": 41, "keep": "x"}"#).unwrap();
        assert_eq!(s.take_storage().unwrap(), None, "loading is not a change");
        tick(&mut s, [0.0; 2]);
        let saved: serde_json::Value = serde_json::from_str(&s.take_storage().unwrap().unwrap()).unwrap();
        assert_eq!(saved["n"], 42);
        assert_eq!(saved["keep"], "x");
        assert_eq!(s.take_storage().unwrap(), None);
    }

    #[test]
    fn audio_buffers_are_filled_from_the_spectrum() {
        let src = "let buf; export function init(v){ buf = engine.registerAudioBuffers(engine.AUDIO_RESOLUTION_16); return v; }\n\
                   export function update(v){ return new Vec3(buf.left[0] * 100, buf.right[15] * 100, buf.average[0] * 100); }";
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (1.0, 1.0)).unwrap();
        assert!(!s.wants_audio());
        s.add(1, "origin", src, "{}", "a").unwrap();
        assert!(s.wants_audio());
        // 64 bands: the left channel is 1.0 in its first four bands, the right 0.5 in its last four
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        l[..4].fill(1.0);
        r[60..].fill(0.5);
        s.set_audio(&l, &r).unwrap();
        let c = s.tick(0.0, 0.03, [0.0; 2], [0.0; 2], (1.0, 1.0), &[]).unwrap();
        // 16 buffer bands average 4 spectrum bands each; average = (left + right) / 2
        assert_eq!(c[0].value[..3], [100.0, 50.0, 50.0]);
    }

    #[test]
    fn scripts_command_sound_layers() {
        let mut sfx = layer(7, "SFX", [0.0; 3]);
        sfx.sound = Some((false, 0.5));
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3]), sfx], (1920.0, 1080.0)).unwrap();
        let src = "'use strict';\n\
                   export function update(v){ return v; }\n\
                   export function applyUserProperties(p){\n\
                     const s = thisScene.getLayer('SFX');\n\
                     if (p.rain === true) s.play(); else if (p.rain === false) s.stop();\n\
                     if (p.vol !== undefined) s.volume = p.vol;\n\
                     if (p.rain !== undefined) thisScene.getLayer('a').scale = new Vec3(s.isPlaying() ? 2 : 1);\n\
                   }";
        s.add(1, "origin", src, "{}", "t").unwrap();
        s.user_properties(r#"{"rain":true,"vol":0.25}"#).unwrap();
        assert_eq!(s.take_sound_commands(), vec![(7, SoundCommand::Play), (7, SoundCommand::Volume(0.25))]);
        assert!(s.take_sound_commands().is_empty(), "drained");
        s.user_properties(r#"{"rain":false}"#).unwrap();
        assert_eq!(s.take_sound_commands(), vec![(7, SoundCommand::Stop)]);
        // layers that are not sounds ignore the calls
        let mut other = SceneScripts::new(&[layer(1, "SFX", [0.0; 3])], (1920.0, 1080.0)).unwrap();
        other.add(1, "origin", src, "{}", "t").unwrap();
        other.user_properties(r#"{"rain":true}"#).unwrap();
        assert!(other.take_sound_commands().is_empty());
    }

    #[test]
    fn shader_constant_scripts_return_values_each_frame() {
        let fx = layer(77, "Clock", [0.0; 3]);
        let mut s = SceneScripts::new(&[fx], (1920.0, 1080.0)).unwrap();
        // the shapes of a coast-scene wallpaper: a flag from a user property, a value read from `shared`, a vector
        let flag = "'use strict';\nexport function update(v){ const x = engine.userProperties.foam; return x === false ? 0 : 1; }";
        let band = "'use strict';\nexport function update(v){ return shared.bands ? shared.bands[2] : 0; }";
        let tint = "'use strict';\nexport function update(v){ return new Vec3(v.x * 2, v.y, 1); }";
        s.add_constant(77, "foam", flag, "{}", "foam", &[1.0]).unwrap();
        s.add_constant(77, "band", band, "{}", "band", &[0.0]).unwrap();
        s.add_constant(77, "tint", tint, "{}", "tint", &[0.25, 0.5, 0.0]).unwrap();
        s.user_properties(r#"{"foam":false}"#).unwrap();
        let c = |prop: &str, value: Vec<f64>| Change { id: 77, prop: prop.into(), value };
        // the first frame reports every constant, the second only what moved
        assert_eq!(tick(&mut s, [0.0; 2]), vec![c("foam", vec![0.0]), c("band", vec![0.0]), c("tint", vec![0.5, 0.5, 1.0])]);
        s.user_properties(r#"{"foam":true}"#).unwrap();
        s.ctx.with(|ctx| ctx.eval::<(), _>("shared.bands = [0, 0, 0.75];").unwrap());
        assert_eq!(tick(&mut s, [0.0; 2]), vec![c("foam", vec![1.0]), c("band", vec![0.75]), c("tint", vec![1.0, 0.5, 1.0])]);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn media_events_reach_effect_scripts_and_animations_report_back() {
        let mut fx = layer(2481, "Current album cover", [0.0; 3]);
        fx.visible = false;
        let mut s = SceneScripts::new(&[fx], (1920.0, 1080.0)).unwrap();
        // the shape of the album-cover scripts: show the effect with the cover, restart the fade, hide after a second
        let visible = "'use strict';\nexport function mediaThumbnailChanged(e){ thisObject.visible = e.hasThumbnail; }";
        let fade = "'use strict';\nexport function mediaThumbnailChanged(e){ if (e.hasThumbnail) { const a = thisObject.getAnimation(); a.stop(); a.play(); } }\n\
                    export function mediaPropertiesChanged(e){ globalThis.__seen = e.title + '/' + e.artist; }";
        s.add(2481, "visible", visible, "{}", "v").unwrap();
        s.add(2481, "multiply", fade, "{}", "m").unwrap();
        assert!(s.wants_media());
        let ev = MediaEvent {
            metadata: true,
            thumbnail: true,
            has_thumbnail: true,
            title: "T".into(),
            artist: "A".into(),
            ..Default::default()
        };
        s.media_event(&ev, 5.0).unwrap();
        let changes = tick(&mut s, [0.0, 0.0]);
        assert_eq!(changes, vec![Change { id: 2481, prop: "visible".into(), value: vec![1.0] }]);
        assert_eq!(
            s.take_anim_commands(),
            vec![(2481, "multiply".to_string(), AnimCommand::Stop), (2481, "multiply".to_string(), AnimCommand::Play)]
        );
        // no cover: hidden again; a position-only report does not restart anything
        s.media_event(&MediaEvent { metadata: true, thumbnail: true, has_thumbnail: false, ..Default::default() }, 5.0).unwrap();
        s.media_event(&MediaEvent { position: 3.0, ..Default::default() }, 5.0).unwrap();
        assert_eq!(tick(&mut s, [0.0, 0.0]), vec![Change { id: 2481, prop: "visible".into(), value: vec![0.0] }]);
        assert!(s.take_anim_commands().is_empty());
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn previous_cover_effect_shows_for_a_second() {
        let mut fx = layer(2483, "Previous album cover", [0.0; 3]);
        fx.visible = false;
        let mut cur = layer(2481, "Current album cover", [0.0; 3]);
        cur.visible = false;
        let mut s = SceneScripts::new(&[cur, fx], (1920.0, 1080.0)).unwrap();
        let hide = "'use strict';\nvar lastHideEvent;\n\
            export function mediaThumbnailChanged(event) {\n\
              if (lastHideEvent) { lastHideEvent(); lastHideEvent = undefined; }\n\
              thisObject.visible = event.hasThumbnail;\n\
              if (event.hasThumbnail) { lastHideEvent = engine.setTimeout(()=>{ thisObject.visible = false; }, 1000); }\n\
            }";
        let show = "'use strict';\nexport function mediaThumbnailChanged(e){ thisObject.visible = e.hasThumbnail; }";
        s.add(2483, "visible", hide, "{}", "p").unwrap();
        s.add(2481, "visible", show, "{}", "c").unwrap();
        let fade = "'use strict';\nexport function mediaThumbnailChanged(e){ if (e.hasThumbnail) { const a = thisObject.getAnimation(); a.stop(); a.play(); } }";
        s.add(2483, "multiply", fade, "{}", "m").unwrap();
        let t = |s: &mut SceneScripts, rt: f64| s.tick(rt, 0.033, [0.0; 2], [0.0; 2], (1920.0, 1080.0), &[]).unwrap();
        // the first report says "no cover"
        s.media_event(&MediaEvent { metadata: true, thumbnail: true, has_thumbnail: false, ..Default::default() }, 5.0).unwrap();
        assert!(t(&mut s, 5.0).is_empty());
        let ev = MediaEvent { metadata: true, thumbnail: true, has_thumbnail: true, ..Default::default() };
        s.media_event(&ev, 50.0).unwrap(); // a long first frame: the last tick was long ago
        let c = t(&mut s, 50.1);
        assert!(c.contains(&Change { id: 2483, prop: "visible".into(), value: vec![1.0] }), "{c:?}");
        assert!(c.contains(&Change { id: 2481, prop: "visible".into(), value: vec![1.0] }), "{c:?}");
        assert!(t(&mut s, 50.5).is_empty());
        let c = t(&mut s, 51.2);
        assert_eq!(c, vec![Change { id: 2483, prop: "visible".into(), value: vec![0.0] }], "the timer hides the right layer");
    }

    #[test]
    fn saved_vectors_come_back_as_vectors() {
        // the shape of the upstream "movable clock" scripts: store thisLayer.origin, read it back on the next run
        let src = "export function init(v){ const s = localStorage.get('pos'); return s ? s.add(new Vec3(1, 0, 0)) : v; }";
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (1.0, 1.0)).unwrap();
        s.load_storage(r#"{"pos": {"x": 10, "y": 20, "z": 0}}"#).unwrap();
        s.add(1, "origin", src, "{}", "a").unwrap();
        let c = s.tick(0.0, 0.03, [0.0; 2], [0.0; 2], (1.0, 1.0), &[]).unwrap();
        assert_eq!(c[0].value[..2], [11.0, 20.0]);
    }

    #[test]
    fn script_errors_are_collected_once() {
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (1.0, 1.0)).unwrap();
        s.add(1, "origin", "export function update(v){ throw new Error('boom'); }", "{}", "a").unwrap();
        tick(&mut s, [0.0; 2]);
        tick(&mut s, [0.0; 2]);
        assert_eq!(s.warnings.len(), 1);
        assert!(s.warnings[0].contains("boom"));
    }

    #[test]
    fn vectors_accept_arrays() {
        let mut s = SceneScripts::new(&[layer(1, "a", [0.0; 3])], (1.0, 1.0)).unwrap();
        s.add(1, "color", "export function update(v){ return new Vec3([0.25, 0.5, 1]); }", "{}", "a").unwrap();
        let c = tick(&mut s, [0.0; 2]);
        assert_eq!(c[0].value, vec![0.25, 0.5, 1.0]);
    }
}
