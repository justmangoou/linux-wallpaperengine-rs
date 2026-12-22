//! Text objects: rasterise the (script-driven) string with fontdue into an RGBA bitmap that backs
//! a generated texture (`_text_<id>`) drawn like any other image.

use crate::textures::Decoded;
use fontdue::layout::{CoordinateSystem, HorizontalAlign, Layout, LayoutSettings, TextStyle, VerticalAlign, WrapStyle};
use fontdue::{Font, FontSettings};
use serde_json::Value as Json;
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};
use we_scene::{Properties, Setting, Value, Vfs};
use we_script::Script;

pub struct TextObject {
    pub id: i32,
    pub texture: String,
    font: Option<Rc<Font>>,
    size: (u32, u32),
    point_size: f32,
    padding: f32,
    halign: HorizontalAlign,
    valign: VerticalAlign,
    script: Option<Script>,
    base: String,
    pub current: String,
    next_check: f32,
}

thread_local! {
    /// Parsed fonts by file name. Parsing builds every glyph's outline (~10 MB for the fonts of Lofi Cafe), and a scene
    /// often has several text objects with the same font, so they share one; it goes when the last of them does.
    static FONTS: std::cell::RefCell<HashMap<String, Weak<Font>>> = Default::default();
}

fn load_font(vfs: &Vfs, name: Option<&str>) -> Option<Rc<Font>> {
    const FALLBACK: &str = "fonts/NotoSans-Regular.ttf";
    for file in name.into_iter().chain([FALLBACK]) {
        if let Some(f) = FONTS.with(|c| c.borrow().get(file).and_then(Weak::upgrade)) {
            return Some(f);
        }
        if let Ok(bytes) = vfs.read(file) {
            if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                let font = Rc::new(font);
                FONTS.with(|c| {
                    let mut c = c.borrow_mut();
                    c.retain(|_, w| w.strong_count() > 0);
                    c.insert(file.to_string(), Rc::downgrade(&font));
                });
                return Some(font);
            }
        }
    }
    None
}

pub(crate) fn json_of(v: &Value) -> Json {
    match v {
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f as f64).map(Json::Number).unwrap_or(Json::Null),
        Value::Str(s) => Json::String(s.clone()),
        Value::Vec2(a) => Json::from(a.to_vec()),
        Value::Vec3(a) => Json::from(a.to_vec()),
        Value::Vec4(a) => Json::from(a.to_vec()),
        Value::Null => Json::Null,
    }
}

impl TextObject {
    pub fn new(vfs: &Vfs, props: &Properties, id: i32, o: &Json) -> Self {
        let num = |k: &str, d: f32| we_scene::setting(o, k, props, Value::Float(d)).resolve(props).as_f32();
        let size = we_scene::setting(o, "size", props, Value::Vec2([0.0; 2])).resolve(props).as_vec2();
        let font = load_font(vfs, o.get("font").and_then(Json::as_str));
        if font.is_none() {
            log::warn!("text object {id}: no usable font");
        }
        let text = o.get("text");
        let base = text
            .and_then(|t| t.get("value"))
            .map(|v| Setting::parse(v, props, false).resolve(props))
            .map(|v| match v {
                Value::Str(s) => s,
                other => other.as_f32().to_string(),
            })
            .unwrap_or_default();
        // script properties: plain values or {"user":..,"value":..} bindings
        let mut overrides = BTreeMap::new();
        if let Some(Json::Object(sp)) = text.and_then(|t| t.get("scriptproperties")) {
            for (k, v) in sp {
                overrides.insert(k.clone(), json_of(&Setting::parse(v, props, false).resolve(props)));
            }
        }
        let script = text.and_then(|t| t.get("script")).and_then(Json::as_str).filter(|s| !s.trim().is_empty()).and_then(|src| {
            Script::load(src, &serde_json::to_string(&overrides).unwrap_or_else(|_| "{}".into()))
                .map_err(|e| log::warn!("text object {id}: script: {e}"))
                .ok()
        });
        let halign = match o.get("horizontalalign").and_then(Json::as_str) {
            Some("left") => HorizontalAlign::Left,
            Some("right") => HorizontalAlign::Right,
            _ => HorizontalAlign::Center,
        };
        let valign = match o.get("verticalalign").and_then(Json::as_str) {
            Some("top") => VerticalAlign::Top,
            Some("bottom") => VerticalAlign::Bottom,
            _ => VerticalAlign::Middle,
        };
        let mut t = Self {
            id,
            texture: we_scene::text_texture_name(id),
            font,
            size: (size[0].round().max(1.0) as u32, size[1].round().max(1.0) as u32),
            point_size: num("pointsize", 16.0).max(1.0),
            padding: num("padding", 0.0).max(0.0),
            halign,
            valign,
            script,
            current: String::new(),
            base,
            next_check: 0.0,
        };
        t.current = t.evaluate(0.0);
        t
    }

    fn evaluate(&self, time: f32) -> String {
        match &self.script {
            Some(s) if s.has("update") => match s.update_text(&self.base, time as f64) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("text object {}: {e}", self.id);
                    self.base.clone()
                }
            },
            _ => self.base.clone(),
        }
    }

    /// Re-run the script (at most twice a second); returns the new string when it changed.
    pub fn poll(&mut self, time: f32) -> Option<&str> {
        if self.script.is_none() || time < self.next_check {
            return None;
        }
        self.next_check = time + 0.5;
        let s = self.evaluate(time);
        if s == self.current {
            return None;
        }
        self.current = s;
        Some(&self.current)
    }

    pub fn bitmap(&self) -> Decoded {
        let (w, h) = self.size;
        let mut px = vec![0u8; (w * h * 4) as usize];
        if let Some(font) = &self.font {
            let pad = self.padding.min(w as f32 / 2.0 - 1.0).min(h as f32 / 2.0 - 1.0).max(0.0);
            let mut layout = Layout::new(CoordinateSystem::PositiveYDown);
            layout.reset(&LayoutSettings {
                x: pad,
                y: pad,
                max_width: Some((w as f32 - 2.0 * pad).max(1.0)),
                max_height: Some((h as f32 - 2.0 * pad).max(1.0)),
                horizontal_align: self.halign,
                vertical_align: self.valign,
                wrap_style: WrapStyle::Word,
                ..Default::default()
            });
            layout.append(&[&**font], &TextStyle::new(&self.current, self.point_size, 0));
            for g in layout.glyphs() {
                if g.width == 0 || g.height == 0 {
                    continue;
                }
                let (m, cov) = font.rasterize_config(g.key);
                for gy in 0..m.height {
                    for gx in 0..m.width {
                        let (x, y) = (g.x as i32 + gx as i32, g.y as i32 + gy as i32);
                        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                            continue;
                        }
                        let a = cov[gy * m.width + gx];
                        let o = ((y as u32 * w + x as u32) * 4) as usize;
                        // coverage union so overlapping glyph edges do not darken
                        px[o..o + 3].fill(255);
                        px[o + 3] = px[o + 3].max(a);
                    }
                }
            }
        }
        Decoded::rgba8(w, h, px)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterises_visible_pixels() {
        let Some(assets) = we_scene::default_assets_dir() else { return };
        let mut vfs = Vfs::new();
        vfs.mount_dir(assets);
        let o: Json = serde_json::json!({
            "font": "fonts/NotoSans-Regular.ttf", "pointsize": 24.0, "size": "200 80", "padding": 4,
            "horizontalalign": "center", "verticalalign": "center", "text": {"value": "Hello"}
        });
        let t = TextObject::new(&vfs, &Properties::new(), 7, &o);
        let d = t.bitmap();
        let lit = d.mips[0].2.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count();
        assert!(lit > 100, "only {lit} lit pixels");
    }
}
