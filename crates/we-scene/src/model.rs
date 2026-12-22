use crate::value::{color_setting, setting, typed_property, Properties, Setting, Value};
use crate::vfs::Vfs;
use crate::{parse_err, Error, Result};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::path::Path;

// The numeric values of these enums match upstream's, so structure dumps stay comparable.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blending {
    Normal = 1,
    Translucent = 2,
    Additive = 3,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Culling {
    Normal = 1,
    Disable = 2,
}

#[derive(Debug, Clone)]
pub struct MaterialPass {
    pub blending: Blending,
    pub cullmode: Culling,
    pub depthtest: bool,
    pub depthwrite: bool,
    pub shader: String,
    pub textures: BTreeMap<i32, String>,
    pub usertextures: BTreeMap<i32, String>,
    pub combos: BTreeMap<String, i32>,
    pub constants: BTreeMap<String, Setting>,
}

#[derive(Debug, Clone)]
pub struct Material {
    pub filename: String,
    pub passes: Vec<MaterialPass>,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub filename: String,
    pub material: Material,
    pub solidlayer: bool,
    pub fullscreen: bool,
    pub passthrough: bool,
    pub autosize: bool,
    pub nopadding: bool,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub puppet: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Fbo {
    pub name: String,
    pub format: String,
    pub scale: f32,
    pub unique: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassCommand {
    Copy,
    Swap,
}

#[derive(Debug, Clone)]
pub struct EffectPass {
    pub material: Option<Material>,
    pub binds: BTreeMap<i32, String>,
    pub command: Option<PassCommand>,
    pub source: Option<String>,
    pub target: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Effect {
    pub name: String,
    pub description: String,
    pub group: String,
    pub preview: String,
    pub dependencies: Vec<String>,
    pub passes: Vec<EffectPass>,
    pub fbos: Vec<Fbo>,
}

#[derive(Debug, Clone)]
pub struct PassOverride {
    pub id: i32,
    pub combos: BTreeMap<String, i32>,
    pub constants: BTreeMap<String, Setting>,
    pub textures: BTreeMap<i32, String>,
    pub usertextures: BTreeMap<i32, String>,
}

#[derive(Debug, Clone)]
pub struct ImageEffect {
    pub id: i32,
    pub name: String,
    pub visible: Setting,
    pub overrides: Vec<PassOverride>,
    pub effect: Effect,
}

#[derive(Debug, Clone)]
pub struct Image {
    pub scale: Setting,
    pub angles: Setting,
    pub visible: Setting,
    pub alpha: Setting,
    pub color: Setting,
    pub alignment: String,
    pub size: Setting,
    pub parallax_depth: Setting,
    pub color_blend_mode: Setting,
    pub brightness: Setting,
    pub model: Model,
    pub effects: Vec<ImageEffect>,
    pub animation_layers: Json,
    /// Set for text objects: the raw object JSON. The renderer rasterises the string into the
    /// texture named [`text_texture_name`].
    pub text: Option<Json>,
}

/// Name of the generated texture backing text object `id`.
pub fn text_texture_name(id: i32) -> String {
    format!("_text_{id}")
}

#[derive(Debug, Clone)]
pub struct Sound {
    /// `loop` or `random` (play, wait between `min_time` and `max_time` seconds, play again).
    pub playback_mode: Option<String>,
    pub sounds: Vec<String>,
    /// 0..1, may be bound to a user property.
    pub volume: Setting,
    pub min_time: f32,
    pub max_time: f32,
    pub start_silent: bool,
}

#[derive(Debug, Clone)]
pub enum ObjectKind {
    Image(Box<Image>),
    Sound(Sound),
    /// Raw object JSON; particle/text systems are interpreted by later phases.
    Particle(Json),
    Text(Json),
    Other,
}

#[derive(Debug, Clone)]
pub struct Object {
    pub id: i32,
    pub name: String,
    pub dependencies: Vec<i32>,
    pub parent: Option<i32>,
    /// Name of the parent puppet's attachment point this object follows.
    pub attachment: Option<String>,
    pub origin: Setting,
    pub scale: Setting,
    pub angles: Setting,
    pub visible: Setting,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone)]
pub struct Camera {
    pub center: [f32; 3],
    pub eye: [f32; 3],
    pub up: [f32; 3],
    pub width: i32,
    pub height: i32,
    pub auto_size: bool,
    pub nearz: Setting,
    pub farz: Setting,
    pub fov: Setting,
    pub fade: Setting,
    pub preview: bool,
    pub parallax_enabled: Setting,
    pub parallax_amount: Setting,
    pub parallax_delay: Setting,
    pub parallax_mouse_influence: Setting,
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub ambient: Setting,
    pub skylight: Setting,
    pub clear: Setting,
    pub clear_enabled: bool,
    pub bloom_enabled: Setting,
    pub bloom_strength: Setting,
    pub bloom_threshold: Setting,
    pub camera: Camera,
    pub objects: Vec<Object>,
}

#[derive(Debug, Clone)]
pub enum Content {
    Scene(Box<Scene>),
    Video(String),
    Web(String),
}

/// A loaded wallpaper project: its metadata, user properties and content.
#[derive(Debug, Clone)]
pub struct Wallpaper {
    pub title: String,
    pub kind: String,
    pub workshop_id: String,
    pub properties: Properties,
    pub supports_audio_processing: bool,
    pub content: Content,
}

fn str_of<'a>(j: &'a Json, k: &str) -> Option<&'a str> {
    j.get(k).and_then(Json::as_str)
}

fn bool_of(j: &Json, k: &str, d: bool) -> bool {
    j.get(k).and_then(Json::as_bool).unwrap_or(d)
}

fn vec3_of(j: &Json, k: &str) -> Result<[f32; 3]> {
    match j.get(k) {
        Some(v) => Ok(Value::parse(v, false).as_vec3()),
        None => parse_err("camera", format!("missing {k}")),
    }
}

fn texture_map(j: Option<&Json>) -> BTreeMap<i32, String> {
    let mut out = BTreeMap::new();
    if let Some(Json::Array(a)) = j {
        for (i, c) in a.iter().enumerate() {
            let name = match c {
                Json::Object(o) => o.get("name").and_then(Json::as_str).map(str::to_string),
                Json::String(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            };
            if let Some(n) = name {
                out.insert(i as i32, n);
            }
        }
    }
    out
}

fn combo_map(j: Option<&Json>) -> BTreeMap<String, i32> {
    let mut out = BTreeMap::new();
    if let Some(Json::Object(o)) = j {
        for (k, v) in o {
            let n = match v {
                Json::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0) as i32,
                Json::Bool(b) => *b as i32,
                Json::String(s) => s.parse().unwrap_or(0),
                _ => 0,
            };
            out.insert(k.clone(), n);
        }
    }
    out
}

fn constants(j: Option<&Json>, props: &Properties) -> BTreeMap<String, Setting> {
    let mut out = BTreeMap::new();
    if let Some(Json::Object(o)) = j {
        for (k, v) in o {
            out.insert(k.clone(), Setting::parse(v, props, false));
        }
    }
    out
}

pub fn parse_material(vfs: &Vfs, filename: &str, props: &Properties) -> Result<Material> {
    let j = vfs.read_json(filename)?;
    let passes = match j.get("passes") {
        Some(Json::Array(a)) => a,
        Some(_) => return Ok(Material { filename: filename.into(), passes: vec![] }),
        None => return parse_err(filename, "Material must have passes to render"),
    };
    let mut out = vec![];
    for p in passes {
        let blending = match str_of(p, "blending").unwrap_or("normal") {
            "additive" => Blending::Additive,
            "translucent" => Blending::Translucent,
            _ => Blending::Normal,
        };
        let cullmode = match str_of(p, "cullmode").unwrap_or("nocull") {
            "normal" => Culling::Normal,
            _ => Culling::Disable,
        };
        let Some(shader) = str_of(p, "shader") else {
            return parse_err(filename, "Material pass must have a shader");
        };
        out.push(MaterialPass {
            blending,
            cullmode,
            depthtest: str_of(p, "depthtest") == Some("enabled"),
            depthwrite: str_of(p, "depthwrite") == Some("enabled"),
            shader: shader.to_string(),
            textures: texture_map(p.get("textures")),
            usertextures: texture_map(p.get("usertextures")),
            combos: combo_map(p.get("combos")),
            constants: constants(p.get("constantshadervalues"), props),
        });
    }
    Ok(Material { filename: filename.into(), passes: out })
}

pub fn parse_model(vfs: &Vfs, filename: &str, props: &Properties) -> Result<Model> {
    let j = vfs.read_json(filename)?;
    let Some(mat) = str_of(&j, "material") else {
        return parse_err(filename, "Model must have a material");
    };
    Ok(Model {
        filename: filename.into(),
        material: parse_material(vfs, mat, props)?,
        solidlayer: bool_of(&j, "solidlayer", false),
        fullscreen: bool_of(&j, "fullscreen", false),
        passthrough: bool_of(&j, "passthrough", false),
        autosize: bool_of(&j, "autosize", false),
        nopadding: bool_of(&j, "nopadding", false),
        width: j.get("width").and_then(Json::as_i64).map(|v| v as i32),
        height: j.get("height").and_then(Json::as_i64).map(|v| v as i32),
        puppet: str_of(&j, "puppet").map(str::to_string),
    })
}

pub fn parse_effect(vfs: &Vfs, filename: &str, props: &Properties) -> Result<Effect> {
    let j = vfs.read_json(filename)?;
    let Some(Json::Array(passes)) = j.get("passes") else {
        return parse_err(filename, "Effect file must have passes");
    };
    let mut out_passes = vec![];
    for p in passes {
        let command = str_of(p, "command").map(|c| if c == "copy" { PassCommand::Copy } else { PassCommand::Swap });
        let mut binds = BTreeMap::new();
        if let Some(Json::Array(b)) = p.get("bind") {
            for e in b {
                let (Some(i), Some(n)) = (e.get("index").and_then(Json::as_i64), str_of(e, "name")) else {
                    return parse_err(filename, "Texture binds must have index and name");
                };
                binds.insert(i as i32, n.to_string());
            }
        }
        let material = match str_of(p, "material") {
            Some(m) => Some(parse_material(vfs, m, props)?),
            None => None,
        };
        if command.is_some() && (str_of(p, "source").is_none() || str_of(p, "target").is_none()) {
            return parse_err(filename, "Effect command must have source and target");
        }
        out_passes.push(EffectPass {
            material,
            binds,
            command,
            source: str_of(p, "source").map(str::to_string),
            target: str_of(p, "target").map(str::to_string),
        });
    }
    let mut fbos = vec![];
    if let Some(Json::Array(a)) = j.get("fbos") {
        for f in a {
            let Some(name) = str_of(f, "name") else { return parse_err(filename, "FBO must have a name") };
            fbos.push(Fbo {
                name: name.into(),
                format: str_of(f, "format").unwrap_or("rgba8888").into(),
                scale: f.get("scale").and_then(Json::as_f64).unwrap_or(1.0) as f32,
                unique: bool_of(f, "unique", false),
            });
        }
    }
    let deps = match j.get("dependencies") {
        Some(Json::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
        _ => vec![],
    };
    Ok(Effect {
        name: str_of(&j, "name").unwrap_or("").into(),
        description: str_of(&j, "description").unwrap_or("").into(),
        group: str_of(&j, "group").unwrap_or("").into(),
        preview: str_of(&j, "preview").unwrap_or("").into(),
        dependencies: deps,
        passes: out_passes,
        fbos,
    })
}

fn parse_image(vfs: &Vfs, o: &Json, file: &str, props: &Properties) -> Result<Image> {
    let mut model = parse_model(vfs, file, props)?;
    let mut effects = vec![];
    if let Some(Json::Array(a)) = o.get("effects") {
        for e in a {
            let Some(f) = str_of(e, "file") else { return parse_err(file, "Image effect must have an effect") };
            let mut overrides = vec![];
            if let Some(Json::Array(ps)) = e.get("passes") {
                for p in ps {
                    overrides.push(PassOverride {
                        id: p.get("id").and_then(Json::as_i64).unwrap_or(-1) as i32,
                        combos: combo_map(p.get("combos")),
                        constants: constants(p.get("constantshadervalues"), props),
                        textures: texture_map(p.get("textures")),
                        usertextures: texture_map(p.get("usertextures")),
                    });
                }
            }
            effects.push(ImageEffect {
                id: e.get("id").and_then(Json::as_i64).unwrap_or(-1) as i32,
                name: str_of(e, "name").unwrap_or("Effect without name").into(),
                visible: setting(e, "visible", props, Value::Bool(true)),
                overrides,
                effect: parse_effect(vfs, f, props)?,
            });
        }
    }
    // `instance` can add textures to the first pass.
    if let (Some(inst @ Json::Object(_)), Some(first)) = (o.get("instance"), model.material.passes.first_mut()) {
        for (k, v) in texture_map(inst.get("textures")) {
            first.textures.entry(k).or_insert(v);
        }
        for (k, v) in texture_map(inst.get("usertextures")) {
            first.usertextures.entry(k).or_insert(v);
        }
    }
    let alignment = str_of(o, "horizontalalign").or_else(|| str_of(o, "alignment")).unwrap_or("center");
    Ok(Image {
        scale: setting(o, "scale", props, Value::Vec3([1.0; 3])),
        angles: setting(o, "angles", props, Value::Vec3([0.0; 3])),
        visible: setting(o, "visible", props, Value::Bool(true)),
        alpha: setting(o, "alpha", props, Value::Float(1.0)),
        color: color_setting(o, "color", props, Value::Vec3([1.0; 3])),
        alignment: alignment.into(),
        size: setting(o, "size", props, Value::Vec2([0.0; 2])),
        parallax_depth: setting(o, "parallaxDepth", props, Value::Vec2([0.0; 2])),
        color_blend_mode: setting(o, "colorBlendMode", props, Value::Int(0)),
        brightness: setting(o, "brightness", props, Value::Float(1.0)),
        model,
        effects,
        animation_layers: o.get("animationlayers").cloned().unwrap_or(Json::Null),
        text: None,
    })
}

fn parse_object(vfs: &Vfs, o: &Json, props: &Properties) -> Result<Object> {
    let id = o.get("id").and_then(Json::as_i64).map(|v| v as i32);
    let name = match o.get("name") {
        Some(Json::String(s)) => s.clone(),
        Some(Json::Number(n)) => n.to_string(),
        _ => "unknown".into(),
    };
    let deps = match o.get("dependencies") {
        Some(Json::Array(a)) => a.iter().filter_map(|x| x.as_i64().map(|v| v as i32)).collect(),
        _ => vec![],
    };
    let mut obj = Object {
        id: id.unwrap_or(-1),
        name,
        dependencies: deps,
        parent: o.get("parent").and_then(Json::as_i64).map(|v| v as i32),
        attachment: str_of(o, "attachment").map(str::to_string),
        origin: setting(o, "origin", props, Value::Vec3([0.0; 3])),
        scale: setting(o, "scale", props, Value::Vec3([1.0; 3])),
        angles: setting(o, "angles", props, Value::Vec3([0.0; 3])),
        visible: setting(o, "visible", props, Value::Bool(true)),
        kind: ObjectKind::Other,
    };
    let has_particle = match o.get("particle") {
        Some(Json::Object(_)) => true,
        Some(Json::String(s)) => !s.is_empty() && s != "None",
        _ => false,
    };
    obj.kind = if let Some(Json::String(img)) = o.get("image") {
        ObjectKind::Image(Box::new(parse_image(vfs, o, img, props)?))
    } else if let Some(Json::Array(s)) = o.get("sound") {
        ObjectKind::Sound(Sound {
            playback_mode: str_of(o, "playbackmode").map(str::to_string),
            sounds: s.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            volume: setting(o, "volume", props, Value::Float(1.0)),
            min_time: o.get("mintime").and_then(Json::as_f64).unwrap_or(1.0) as f32,
            max_time: o.get("maxtime").and_then(Json::as_f64).unwrap_or(5.0) as f32,
            start_silent: bool_of(o, "startsilent", false),
        })
    } else if has_particle {
        ObjectKind::Particle(o.clone())
    } else if o.get("text").is_some() {
        // A text object is an image whose base texture is generated at runtime.
        let tid = obj.id;
        let tex = text_texture_name(tid);
        let model_path = format!("models/{tex}.json");
        vfs.insert_memory(&model_path, format!(r#"{{"material":"materials/{tex}.json","autosize":false}}"#).into_bytes());
        vfs.insert_memory(
            &format!("materials/{tex}.json"),
            format!(r#"{{"passes":[{{"blending":"translucent","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled","shader":"genericimage2","textures":["{tex}"]}}]}}"#).into_bytes(),
        );
        let mut img = parse_image(vfs, o, &model_path, props)?;
        img.text = Some(o.clone());
        ObjectKind::Image(Box::new(img))
    } else {
        ObjectKind::Other
    };
    Ok(obj)
}

pub fn parse_scene(vfs: &Vfs, file: &str, props: &Properties) -> Result<Scene> {
    let j = vfs.read_json(file)?;
    let (Some(cam), Some(gen), Some(Json::Array(objs))) = (j.get("camera"), j.get("general"), j.get("objects")) else {
        return parse_err(file, "Scenes must have camera, general and objects sections");
    };
    let Some(proj) = gen.get("orthogonalprojection") else {
        return parse_err(file, "General section must have orthogonal projection info");
    };
    let auto = bool_of(proj, "auto", false);
    let dim = |k: &str| -> Result<i32> {
        if auto {
            return Ok(0);
        }
        match proj.get(k).and_then(Json::as_i64) {
            Some(v) => Ok(v as i32),
            None => parse_err(file, format!("Projection must have a {k}")),
        }
    };
    let camera = Camera {
        center: vec3_of(cam, "center")?,
        eye: vec3_of(cam, "eye")?,
        up: vec3_of(cam, "up")?,
        width: dim("width")?,
        height: dim("height")?,
        auto_size: auto,
        nearz: setting(cam, "nearz", props, Value::Float(0.0)),
        farz: setting(cam, "farz", props, Value::Float(1000.0)),
        fov: setting(cam, "fov", props, Value::Float(50.0)),
        fade: setting(gen, "camerafade", props, Value::Bool(false)),
        preview: bool_of(gen, "camerapreview", false),
        parallax_enabled: setting(gen, "cameraparallax", props, Value::Bool(false)),
        parallax_amount: setting(gen, "cameraparallaxamount", props, Value::Float(1.0)),
        parallax_delay: setting(gen, "cameraparallaxdelay", props, Value::Float(0.0)),
        parallax_mouse_influence: setting(gen, "cameraparallaxmouseinfluence", props, Value::Float(1.0)),
    };
    let mut objects = vec![];
    for o in objs {
        objects.push(parse_object(vfs, o, props)?);
    }
    Ok(Scene {
        ambient: color_setting(gen, "ambientcolor", props, Value::Vec3([0.0; 3])),
        skylight: color_setting(gen, "skylightcolor", props, Value::Vec3([0.0; 3])),
        clear: color_setting(gen, "clearcolor", props, Value::Vec3([1.0; 3])),
        clear_enabled: bool_of(gen, "clearenabled", true),
        bloom_enabled: setting(gen, "bloom", props, Value::Bool(false)),
        bloom_strength: setting(gen, "bloomstrength", props, Value::Float(0.0)),
        bloom_threshold: setting(gen, "bloomthreshold", props, Value::Float(0.0)),
        camera,
        objects,
    })
}

fn parse_properties(general: Option<&Json>) -> (Properties, BTreeMap<String, String>) {
    let mut out = Properties::new();
    let mut types = BTreeMap::new();
    let Some(Json::Object(p)) = general.and_then(|g| g.get("properties")) else { return (out, types) };
    for (name, def) in p {
        let ty = def.get("type").and_then(Json::as_str);
        if matches!(ty, None | Some("group")) {
            continue;
        }
        let ty = ty.unwrap_or("");
        let v = def.get("value").map(|v| typed_property(ty, v)).unwrap_or(Value::Null);
        out.insert(name.clone(), v);
        types.insert(name.clone(), ty.to_string());
    }
    (out, types)
}

impl Wallpaper {
    /// Load a workshop item directory (containing `project.json`).
    /// `overrides` are `--set-property name=value` pairs applied over the defaults.
    pub fn load(dir: &Path, assets_dir: Option<&Path>, overrides: &[(String, String)]) -> Result<Self> {
        let vfs = Vfs::for_project(dir, assets_dir)?;
        Self::load_with(&vfs, dir, overrides)
    }

    /// Like [`Wallpaper::load`], with a file system the caller has already mounted.
    pub fn load_with(vfs: &Vfs, dir: &Path, overrides: &[(String, String)]) -> Result<Self> {
        let text = std::fs::read_to_string(dir.join("project.json"))
            .map_err(|_| Error::NotFound(dir.join("project.json").display().to_string()))?;
        let j: Json = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        let Some(kind) = str_of(&j, "type") else { return parse_err("project.json", "Project type missing") };
        let kind = kind.to_ascii_lowercase();
        let general = j.get("general");
        let (mut properties, types) = parse_properties(general);
        for (k, v) in overrides {
            let ty = types.get(k).map(String::as_str).unwrap_or("");
            properties.insert(k.clone(), typed_property(ty, &Json::String(v.clone())));
        }
        let Some(file) = str_of(&j, "file") else { return parse_err("project.json", "Project's main file missing") };
        let content = match kind.as_str() {
            "scene" => Content::Scene(Box::new(parse_scene(vfs, file, &properties)?)),
            "video" => Content::Video(file.into()),
            "web" => Content::Web(file.into()),
            k => return parse_err("project.json", format!("Unsupported project type {k}")),
        };
        let workshop_id = match j.get("workshopid") {
            Some(Json::Number(n)) => n.to_string(),
            Some(Json::String(s)) => s.clone(),
            _ => "0".into(),
        };
        Ok(Wallpaper {
            title: str_of(&j, "title").unwrap_or("").into(),
            kind,
            workshop_id,
            properties,
            supports_audio_processing: general.is_some_and(|g| bool_of(g, "supportsaudioprocessing", false)),
            content,
        })
    }
}
