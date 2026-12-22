//! Text dump matching upstream's `--dump-structure` (`StringPrinter`) so we can diff
//! against upstream. Intentionally a direct translation, quirks included.

use crate::model::*;

struct P {
    out: String,
    level: usize,
}

impl P {
    fn inc(&mut self) {
        self.level += 1;
    }
    fn dec(&mut self) {
        self.level = self.level.saturating_sub(1);
    }
    fn nl(&mut self) {
        self.out.push('\n');
        for _ in 0..self.level {
            self.out.push('\t');
        }
    }
    fn w(&mut self, s: impl AsRef<str>) {
        self.out.push_str(s.as_ref());
    }
}

/// C++ `ostream << float` (%g, 6 significant digits).
fn g6(x: f32) -> String {
    if x == 0.0 {
        return "0".into();
    }
    let exp = (x.abs() as f64).log10().floor() as i32;
    if !(-5..6).contains(&exp) {
        let s = format!("{:.5e}", x);
        let (m, e) = s.split_once('e').unwrap();
        let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
        let e: i32 = e.parse().unwrap();
        return format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    let dec = (5 - exp).max(0) as usize;
    let s = format!("{:.*}", dec, x);
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Print the wallpaper in the format of upstream's `--dump-structure`.
pub fn dump(w: &Wallpaper) -> String {
    let mut p = P { out: String::new(), level: 0 };
    match &w.content {
        Content::Video(f) => {
            p.w(format!("Video wallpaper: {f}"));
            p.nl();
        }
        Content::Web(f) => {
            p.w(format!("Web wallpaper: {f}"));
            p.nl();
        }
        Content::Scene(s) => {
            p.w("Scene wallpaper: ");
            p.inc();
            p.nl();
            p.w(format!("Objects count: {}", s.objects.len()));
            p.inc();
            for o in &s.objects {
                p.nl();
                object(&mut p, o, w);
                p.nl();
            }
            p.dec();
        }
    }
    p.out
}

fn object(p: &mut P, o: &Object, w: &Wallpaper) {
    let _ = w;
    p.w(format!("Object {} {}:", o.id, o.name));
    p.inc();
    p.nl();
    p.w(format!("Dependencies ({}): ", o.dependencies.len()));
    for d in &o.dependencies {
        p.w(format!("{d}, "));
    }
    match &o.kind {
        // text objects are images with a generated texture; upstream dumps them without a model
        ObjectKind::Image(i) if i.text.is_none() => {
            p.nl();
            image(p, i);
        }
        ObjectKind::Sound(s) => {
            p.nl();
            p.w(format!("Sounds: {}", s.sounds.len()));
            p.inc();
            for f in &s.sounds {
                p.nl();
                p.w(format!("Filename {f}"));
            }
            p.dec();
        }
        _ => {}
    }
    p.dec();
}

fn image(p: &mut P, i: &Image) {
    model(p, &i.model);
    p.nl();
    p.w(format!("Image effects count: {}", i.effects.len()));
    p.inc();
    for e in &i.effects {
        p.nl();
        image_effect(p, e);
    }
    p.dec();
}

fn b(x: bool) -> i32 {
    x as i32
}

fn model(p: &mut P, m: &Model) {
    p.w(format!("Model {}:", m.filename));
    p.inc();
    p.nl();
    p.w(format!("Autosize: {}", b(m.autosize)));
    p.nl();
    p.w(format!("Passthrough: {}", b(m.passthrough)));
    p.nl();
    p.w(format!("Fullscreen: {}", b(m.fullscreen)));
    p.nl();
    p.w(format!("No padding: {}", b(m.nopadding)));
    p.nl();
    p.w(format!("Solid layer: {}", b(m.solidlayer)));
    p.nl();
    if let Some(v) = m.width {
        p.w(format!("Width: {v}"));
        p.nl();
    }
    if let Some(v) = m.height {
        p.w(format!("Height: {v}"));
        p.nl();
    }
    material(p, &m.material);
    p.dec();
}

fn image_effect(p: &mut P, e: &ImageEffect) {
    p.w(format!("Image effect {}:", e.id));
    p.inc();
    p.nl();
    p.w(format!("Default visibility status: {}", b(e.visible.value.as_bool())));
    effect(p, &e.effect);
    p.nl();
    p.w(format!("Effect overrides count: {}", e.overrides.len()));
    p.inc();
    for o in &e.overrides {
        p.nl();
        p.w(format!("Pass override {}:", o.id));
        p.inc();
        p.nl();
        p.w(format!("Textures count: {}", o.textures.len()));
        if !o.textures.is_empty() {
            p.inc();
            for (i, t) in &o.textures {
                p.nl();
                p.w(format!("Texture {i}: {t}"));
            }
            p.dec();
        }
        p.nl();
        p.w(format!("Combos count: {}", o.combos.len()));
        if !o.combos.is_empty() {
            p.inc();
            for (k, v) in &o.combos {
                p.nl();
                p.w(format!("Combo {k}={v}"));
            }
            p.dec();
        }
        p.nl();
        p.w(format!("Constants count: {}", o.constants.len()));
        if !o.constants.is_empty() {
            p.inc();
            for (k, v) in &o.constants {
                p.nl();
                p.w(format!("Constant {k}={}", v.value.to_dump_string()));
            }
            p.dec();
        }
        p.dec();
    }
    p.dec();
    p.dec();
}

fn effect(p: &mut P, e: &Effect) {
    p.nl();
    p.w(format!("Effect {}:", e.name));
    p.inc();
    if !e.description.is_empty() {
        p.nl();
        p.w(format!("Description: {}", e.description));
    }
    if !e.dependencies.is_empty() {
        p.nl();
        p.w(format!("Dependencies count: {}", e.dependencies.len()));
        p.inc();
        for d in &e.dependencies {
            p.nl();
            p.w(format!("Dependency: {d}"));
        }
        p.dec();
    }
    if !e.group.is_empty() {
        p.nl();
        p.w(format!("Group: {}", e.group));
    }
    if !e.preview.is_empty() {
        p.nl();
        p.w(format!("Preview: {}", e.preview));
    }
    p.nl();
    p.w(format!("Passes count: {}", e.passes.len()));
    p.inc();
    for (n, pass) in e.passes.iter().enumerate() {
        p.nl();
        p.w(format!("Pass {}:", n + 1));
        p.inc();
        p.nl();
        effect_pass(p, pass);
        p.dec();
    }
    p.dec();
    p.nl();
    p.w(format!("FBOs count: {}", e.fbos.len()));
    p.inc();
    for f in &e.fbos {
        p.nl();
        p.w(format!("FBO {}:", f.name));
        p.inc();
        p.nl();
        p.w(format!("Format: {}", f.format));
        p.nl();
        p.w(format!("Scale: {}", g6(f.scale)));
        p.dec();
    }
    p.dec();
    p.dec();
}

fn effect_pass(p: &mut P, e: &EffectPass) {
    if let Some(c) = e.command {
        p.w(format!("Command: {}", if c == PassCommand::Copy { "copy" } else { "swap" }));
        if e.target.is_some() || e.source.is_some() {
            p.nl();
        }
    }
    if let Some(t) = &e.target {
        p.w(format!("Target: {t}"));
        if e.source.is_some() {
            p.nl();
        }
    }
    if let Some(s) = &e.source {
        p.w(format!("Source: {s}"));
    }
    if !e.binds.is_empty() {
        if e.target.is_some() {
            p.nl();
        }
        p.w(format!("Binds count: {}", e.binds.len()));
        p.inc();
        for (i, t) in &e.binds {
            p.nl();
            p.w(format!("Bind {i}: {t}"));
        }
        p.dec();
    }
    if e.target.is_some() || !e.binds.is_empty() {
        p.nl();
    }
    if let Some(m) = &e.material {
        material(p, m);
    }
}

fn material(p: &mut P, m: &Material) {
    p.w(format!("Material {}:", m.filename));
    p.inc();
    p.nl();
    p.w(format!("Passes count: {}", m.passes.len()));
    p.inc();
    for pass in &m.passes {
        p.nl();
        p.w(format!("Pass {}:", pass.shader));
        p.inc();
        p.nl();
        p.w(format!("Depth test: {}", if pass.depthtest { 2 } else { 1 }));
        p.nl();
        p.w(format!("Depth write: {}", if pass.depthwrite { 2 } else { 1 }));
        p.nl();
        p.w(format!("Blend mode: {}", pass.blending as i32));
        p.nl();
        p.w(format!("Culling mode: {}", pass.cullmode as i32));
        if !pass.textures.is_empty() {
            p.nl();
            p.w(format!("Textures count: {}", pass.textures.len()));
            p.inc();
            for (i, t) in &pass.textures {
                p.nl();
                p.w(format!("Texture {i}: {t}"));
            }
            p.dec();
        }
        if !pass.combos.is_empty() {
            p.nl();
            p.w(format!("Combos count: {}", pass.combos.len()));
            p.inc();
            for (k, v) in &pass.combos {
                p.nl();
                p.w(format!("Combo {k}: {v}"));
            }
            p.dec();
        }
        p.dec();
    }
    p.dec();
    p.dec();
}

/// Normalise a dump for comparison: strip trailing whitespace and blank lines.
pub fn normalize(s: &str) -> Vec<String> {
    s.lines().map(|l| l.trim_end().to_string()).filter(|l| !l.is_empty()).collect()
}
