//! Renders hand-made scenes (own shaders, textures generated here, no Wallpaper Engine content) through the whole
//! pipeline on whatever Vulkan device exists (lavapipe in CI) and checks pixels and validation messages. This is the
//! regression net that works without a Steam install.

use std::path::{Path, PathBuf};
use we_gpu::{Context, ContextOptions};
use we_render::{Clamp, RenderOptions, Renderer, Scaling};
use we_scene::{Vfs, Wallpaper};

const VERT: &str =
    "attribute vec3 a_Position;\nattribute vec2 a_TexCoord;\nuniform mat4 g_ModelViewProjectionMatrix;\nvarying vec2 v_TexCoord;\n\
                    void main() {\n gl_Position = mul(vec4(a_Position, 1.0), g_ModelViewProjectionMatrix);\n v_TexCoord = a_TexCoord;\n}\n";

/// Samples the texture and multiplies it by a tint constant.
const TINT_FRAG: &str =
    "uniform sampler2D g_Texture0;\nuniform vec3 g_Tint; // {\"material\":\"tint\",\"default\":\"1 1 1\"}\nvarying vec2 v_TexCoord;\n\
                         void main() {\n vec4 c = texSample2D(g_Texture0, v_TexCoord);\n gl_FragColor = vec4(c.rgb * g_Tint, c.a);\n}\n";

/// An effect that inverts the colours of what it is given.
const INVERT_FRAG: &str = "uniform sampler2D g_Texture0;\nvarying vec2 v_TexCoord;\n\
                           void main() {\n vec4 c = texSample2D(g_Texture0, v_TexCoord);\n gl_FragColor = vec4(1.0 - c.rgb, c.a);\n}\n";

/// A scratch project directory, removed on drop.
struct Project(PathBuf);

impl Project {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("we-synth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Project(dir)
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        let p = self.0.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    /// `objects` is the JSON list body of scene.json.
    fn scene(&self, objects: &str) {
        self.write("project.json", r#"{"type":"scene","file":"scene.json","title":"synthetic"}"#);
        self.write(
            "scene.json",
            format!(
                r#"{{"camera":{{"center":"0 0 0","eye":"0 0 1","up":"0 1 0"}},
                    "general":{{"clearcolor":"0 0 0","orthogonalprojection":{{"width":1920,"height":1080}}}},
                    "objects":[{objects}]}}"#
            ),
        );
        self.write("shaders/synth.vert", VERT);
        self.write("shaders/synth.frag", TINT_FRAG);
        self.write("shaders/invert.vert", VERT);
        self.write("shaders/invert.frag", INVERT_FRAG);
        self.write(
            "materials/synth.json",
            r#"{"passes":[{"shader":"synth","blending":"normal","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled",
                "textures":["quads"],"constantshadervalues":{"tint":"1 1 1"}}]}"#,
        );
        self.write("models/synth.json", r#"{"material":"materials/synth.json"}"#);
        self.write("materials/quads.tex", quads_tex());
        self.write(
            "materials/invert.json",
            r#"{"passes":[{"shader":"invert","blending":"normal","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled"}]}"#,
        );
        self.write(
            "effects/invert.json",
            r#"{"name":"invert","passes":[{"material":"materials/invert.json","bind":[{"name":"previous","index":0}]}]}"#,
        );
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A 400x400 nearest-filtered texture of four colour quadrants: red, green / blue, white (top row first).
fn quads_tex() -> Vec<u8> {
    const N: u32 = 400;
    let mut v = vec![];
    let cstr = |v: &mut Vec<u8>, s: &str| {
        v.extend_from_slice(s.as_bytes());
        v.push(0);
    };
    cstr(&mut v, "TEXV0005");
    cstr(&mut v, "TEXI0001");
    for x in [0u32, 1 /* no interpolation */, N, N, N, N, 0] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    cstr(&mut v, "TEXB0001");
    v.extend_from_slice(&1u32.to_le_bytes()); // images
    v.extend_from_slice(&1u32.to_le_bytes()); // mips
    for x in [N, N, N * N * 4] {
        v.extend_from_slice(&x.to_le_bytes()); // width, height, byte size
    }
    for y in 0..N {
        for x in 0..N {
            let px: [u8; 4] = match (x < N / 2, y < N / 2) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 255, 255],
            };
            v.extend_from_slice(&px);
        }
    }
    v
}

/// A sprite particle shader written for this test (the real ones ship with Wallpaper Engine): each particle is a square
/// of `size` scene units around its position, drawn in its own colour.
const PARTICLE_VERT: &str = "attribute vec3 a_Position;\nattribute vec4 a_TexCoordVec4;\nattribute vec4 a_Color;\n\
                             uniform mat4 g_ModelViewProjectionMatrix;\nvarying vec4 v_Color;\n\
                             void main() {\n vec3 p = a_Position + vec3((a_TexCoordVec4.xy - 0.5) * a_TexCoordVec4.w, 0.0);\n\
                             gl_Position = mul(vec4(p, 1.0), g_ModelViewProjectionMatrix);\n v_Color = a_Color;\n}\n";
const PARTICLE_FRAG: &str = "varying vec4 v_Color;\nvoid main() {\n gl_FragColor = v_Color;\n}\n";

/// A particle system at the centre of the scene: `rate` red squares of 100 units per second with a 100 s life,
/// moving with `velocity` (scene units per second).
fn particle_scene(p: &Project, rate: f32, velocity: &str) {
    p.write("shaders/synthparticle.vert", PARTICLE_VERT);
    p.write("shaders/synthparticle.frag", PARTICLE_FRAG);
    p.write(
        "materials/synthparticle.json",
        r#"{"passes":[{"shader":"synthparticle","blending":"normal","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled"}]}"#,
    );
    p.write(
        "particles/synth.json",
        format!(
            r#"{{"material":"materials/synthparticle.json","maxcount":1000,
                "emitter":[{{"id":1,"name":"sphererandom","rate":{rate},"distancemin":0,"distancemax":0,"directions":"1 1 0"}}],
                "initializer":[
                  {{"id":2,"name":"lifetimerandom","min":100,"max":100}},
                  {{"id":3,"name":"sizerandom","min":100,"max":100}},
                  {{"id":4,"name":"colorrandom","min":"255 0 0","max":"255 0 0"}},
                  {{"id":5,"name":"velocityrandom","min":"{velocity}","max":"{velocity}"}}],
                "operator":[{{"id":6,"name":"movement"}}],
                "renderer":[{{"id":7,"name":"sprite"}}]}}"#
        ),
    );
}

fn image_object(extra: &str) -> String {
    format!(
        r#"{{"id":10,"name":"quads","image":"models/synth.json","origin":"960 540 0","size":"400 400","scale":"1 1 1",
            "angles":"0 0 0","visible":true {extra}}}"#
    )
}

/// Render at 480x270 (the scene is 1920x1080, so scene units / 4). `None` when there is no Vulkan device.
fn render(dir: &Path, time: f32) -> Option<image::RgbaImage> {
    render_at(dir, &[time]).map(|mut v| v.remove(0))
}

/// Consecutive frames of one renderer, one image per time.
fn render_at(dir: &Path, times: &[f32]) -> Option<Vec<image::RgbaImage>> {
    let ctx = match Context::new(&ContextOptions { validation: true, device_hint: None, ..Default::default() }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping, no Vulkan: {e}");
            return None;
        }
    };
    let vfs = Vfs::for_project(dir, None).unwrap();
    let w = Wallpaper::load_with(&vfs, dir, &[]).unwrap();
    let scale = std::env::var("SYNTH_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let opts = RenderOptions { output_size: (480, 270), render_scale: scale, project_dir: Some(dir.to_path_buf()), ..Default::default() };
    let mut r = Renderer::new(&ctx, &vfs, &w, &opts).unwrap();
    r.set_output(480, 270, Scaling::Stretch);
    let imgs: Vec<_> = times.iter().map(|t| r.screenshot(*t, 480, 270, Scaling::Stretch).unwrap()).collect();
    assert!(r.stats.images_skipped.is_empty(), "skipped: {:?}", r.stats.images_skipped);
    if let (Some(d), Some(img)) = (std::env::var_os("WE_SYNTH_DUMP"), imgs.last()) {
        img.save(d).unwrap();
    }
    drop(r);
    assert_eq!(ctx.validation_errors(), 0, "{:?}", ctx.validation_log());
    Some(imgs)
}

/// The scene shown on a square 480x480 output with `fit` scaling (the scene is 16:9, so a band above and below stays
/// uncovered), with the given clamp mode.
fn render_fit(dir: &Path, clamp: Clamp) -> Option<image::RgbaImage> {
    let ctx = match Context::new(&ContextOptions { validation: true, device_hint: None, ..Default::default() }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping, no Vulkan: {e}");
            return None;
        }
    };
    let vfs = Vfs::for_project(dir, None).unwrap();
    let w = Wallpaper::load_with(&vfs, dir, &[]).unwrap();
    let opts = RenderOptions { output_size: (480, 480), ..Default::default() };
    let mut r = Renderer::new(&ctx, &vfs, &w, &opts).unwrap();
    r.set_present_clamp(clamp);
    let img = r.screenshot(0.0, 480, 480, Scaling::Fit).unwrap();
    drop(r);
    assert_eq!(ctx.validation_errors(), 0, "{:?}", ctx.validation_log());
    Some(img)
}

fn px(img: &image::RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let p = img.get_pixel(x, y).0;
    [p[0], p[1], p[2]]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2)
}

#[test]
fn image_shows_its_texture_the_right_way_up() {
    let p = Project::new("image");
    p.scene(&image_object(""));
    let Some(img) = render(&p.0, 0.0) else { return };
    // the 400x400 image sits in the middle: x 190..290, y 85..185 at this size
    assert!(near(px(&img, 215, 110), [255, 0, 0]), "top-left quadrant: {:?}", px(&img, 215, 110));
    assert!(near(px(&img, 265, 110), [0, 255, 0]), "top-right: {:?}", px(&img, 265, 110));
    assert!(near(px(&img, 215, 160), [0, 0, 255]), "bottom-left: {:?}", px(&img, 215, 160));
    assert!(near(px(&img, 265, 160), [255, 255, 255]), "bottom-right: {:?}", px(&img, 265, 160));
    assert!(near(px(&img, 20, 20), [0, 0, 0]), "outside the image is the clear colour");
}

#[test]
fn effects_run_and_can_be_switched_off() {
    let effect = |visible: bool| {
        format!(r#", "effects":[{{"id":11,"name":"inv","file":"effects/invert.json","visible":{visible},"passes":[{{"id":12}}]}}]"#)
    };
    let p = Project::new("effect");
    p.scene(&image_object(&effect(true)));
    let Some(img) = render(&p.0, 0.0) else { return };
    assert!(near(px(&img, 215, 110), [0, 255, 255]), "red inverted: {:?}", px(&img, 215, 110));
    assert!(near(px(&img, 265, 160), [0, 0, 0]), "white inverted: {:?}", px(&img, 265, 160));
    p.scene(&image_object(&effect(false)));
    let img = render(&p.0, 0.0).unwrap();
    assert!(near(px(&img, 215, 110), [255, 0, 0]), "a hidden effect does nothing: {:?}", px(&img, 215, 110));
}

#[test]
fn scripts_move_objects() {
    let p = Project::new("script");
    let script = "'use strict';\\nexport function update(v) { return new Vec3(1260, 540, 0); }";
    p.scene(&format!(
        r#"{{"id":10,"name":"quads","image":"models/synth.json","origin":{{"script":"{script}","value":"960 540 0"}},
            "size":"400 400","scale":"1 1 1","angles":"0 0 0","visible":true,
            "instance":{{}}}}"#
    ));
    let Some(img) = render(&p.0, 1.0) else { return };
    // moved 300 scene units right = 75 px: the red quadrant is now centred near x 290
    assert!(near(px(&img, 290, 110), [255, 0, 0]), "script moved the object: {:?}", px(&img, 290, 110));
    assert!(near(px(&img, 215, 110), [0, 0, 0]), "nothing left at the old place: {:?}", px(&img, 215, 110));
}

#[test]
fn scripts_can_switch_an_effect_on_while_running() {
    let script = "'use strict';\\nexport function update(v) { return engine.runtime > 0.5; }";
    let p = Project::new("toggle");
    p.scene(&image_object(&format!(
        r#", "effects":[{{"id":11,"name":"inv","file":"effects/invert.json","passes":[{{"id":12}}],
                        "visible":{{"script":"{script}","value":false}}}}]"#
    )));
    let Some(imgs) = render_at(&p.0, &[0.1, 1.0, 1.1]) else { return };
    assert!(near(px(&imgs[0], 215, 110), [255, 0, 0]), "effect off at first: {:?}", px(&imgs[0], 215, 110));
    assert!(near(px(&imgs[1], 215, 110), [0, 255, 255]), "switched on: {:?}", px(&imgs[1], 215, 110));
    assert!(near(px(&imgs[2], 265, 160), [0, 0, 0]), "stays on: {:?}", px(&imgs[2], 265, 160));
}

/// An effect of two passes: invert into an FBO, then multiply what is in the FBO by blue.
fn fbo_effect(p: &Project) {
    p.write(
        "materials/blue.json",
        r#"{"passes":[{"shader":"synth","blending":"normal","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled",
            "constantshadervalues":{"tint":"0 0 1"}}]}"#,
    );
    p.write(
        "effects/fbofx.json",
        r#"{"name":"fbofx","fbos":[{"name":"tmp","scale":1}],"passes":[
            {"material":"materials/invert.json","target":"tmp","bind":[{"name":"previous","index":0}]},
            {"material":"materials/blue.json","bind":[{"name":"tmp","index":0}]}]}"#,
    );
}

#[test]
fn effects_with_fbos_can_be_switched_by_scripts_too() {
    let script = "'use strict';\\nexport function update(v) { return engine.runtime > 0.5; }";
    let p = Project::new("toggle-fbo");
    let effect = |visible: bool| {
        format!(
            r#", "effects":[{{"id":11,"name":"fx","file":"effects/fbofx.json","passes":[{{"id":12}},{{"id":13}}],
                            "visible":{{"script":"{script}","value":{visible}}}}}]"#
        )
    };
    // starting hidden: red, then inverted and multiplied by blue once the script shows it
    p.scene(&image_object(&effect(false)));
    fbo_effect(&p);
    let Some(imgs) = render_at(&p.0, &[0.1, 1.0, 1.1]) else { return };
    assert!(near(px(&imgs[0], 215, 110), [255, 0, 0]), "off at first: {:?}", px(&imgs[0], 215, 110));
    assert!(near(px(&imgs[1], 215, 110), [0, 0, 255]), "on, through its FBO: {:?}", px(&imgs[1], 215, 110));
    assert!(near(px(&imgs[2], 215, 110), [0, 0, 255]), "stays on: {:?}", px(&imgs[2], 215, 110));
}

#[test]
fn many_effects_can_be_switched_by_scripts() {
    // six inverting effects, each switched on a second after the one before: the picture flips with every one
    let p = Project::new("toggle-many");
    let effects: Vec<String> = (0..6)
        .map(|k| {
            format!(
                r#"{{"id":{},"name":"inv{k}","file":"effects/invert.json","passes":[{{"id":{}}}],
                    "visible":{{"script":"'use strict';\nexport function update(v) {{ return engine.runtime > {}; }}","value":false}}}}"#,
                11 + 2 * k,
                12 + 2 * k,
                k as f32 + 0.5
            )
        })
        .collect();
    p.scene(&image_object(&format!(r#", "effects":[{}]"#, effects.join(","))));
    let Some(imgs) = render_at(&p.0, &[0.1, 0.7, 2.0, 3.0, 5.0, 6.0]) else { return };
    let (red, cyan) = ([255, 0, 0], [0, 255, 255]);
    for (img, want, n) in imgs.iter().zip([red, cyan, red, cyan, cyan, red]).zip([0, 1, 2, 3, 5, 6]).map(|((i, w), n)| (i, w, n)) {
        assert!(near(px(img, 215, 110), want), "{n} effects on: {:?}", px(img, 215, 110));
    }
}

#[test]
fn clamp_mode_decides_what_shows_outside_the_scene() {
    let p = Project::new("clamp");
    // the picture covers the whole scene: red / green on top, blue / white below
    p.scene(r#"{"id":10,"name":"quads","image":"models/synth.json","origin":"960 540 0","size":"1920 1080","scale":"1 1 1","angles":"0 0 0","visible":true}"#);
    let at = |c| render_fit(&p.0, c);
    let Some(edge) = at(Clamp::Edge) else { return };
    // the scene occupies y 105..375 of 480; above it (y = 20) is outside
    assert!(near(px(&edge, 100, 150), [255, 0, 0]), "scene top-left: {:?}", px(&edge, 100, 150));
    assert!(near(px(&edge, 100, 20), [255, 0, 0]), "edge: the border row is repeated outward, got {:?}", px(&edge, 100, 20));
    let border = at(Clamp::Border).unwrap();
    assert!(near(px(&border, 100, 20), [0, 0, 0]), "border: black outside, got {:?}", px(&border, 100, 20));
    assert!(near(px(&border, 100, 150), px(&edge, 100, 150)), "inside the scene nothing changes");
    let repeat = at(Clamp::Repeat).unwrap();
    // above the scene the bottom of the picture comes round: blue on the left half
    assert!(near(px(&repeat, 100, 20), [0, 0, 255]), "repeat: tiles, got {:?}", px(&repeat, 100, 20));
}

#[test]
fn particles_spawn_move_and_are_drawn() {
    let p = Project::new("particles");
    p.scene(r#"{"id":20,"name":"sparks","particle":"particles/synth.json","origin":"960 540 0","scale":"1 1 1","angles":"0 0 0","visible":true}"#);
    // still particles all piled up in the middle of the scene (pixel 240, 135 at this output size)
    particle_scene(&p, 50.0, "0 0 0");
    let Some(img) = render(&p.0, 1.0) else { return };
    assert!(near(px(&img, 240, 135), [255, 0, 0]), "particles at the centre: {:?}", px(&img, 240, 135));
    assert!(near(px(&img, 100, 135), [0, 0, 0]), "nothing away from them: {:?}", px(&img, 100, 135));
    assert!(near(px(&img, 380, 135), [0, 0, 0]), "nothing away from them: {:?}", px(&img, 380, 135));

    // the same system with a velocity to the right leaves a trail of particles on the right of the emitter only
    particle_scene(&p, 50.0, "400 0 0");
    let img = render(&p.0, 2.0).unwrap();
    assert!(near(px(&img, 330, 135), [255, 0, 0]), "particles moved right: {:?}", px(&img, 330, 135));
    assert!(near(px(&img, 150, 135), [0, 0, 0]), "none to the left: {:?}", px(&img, 150, 135));
}

#[test]
fn the_object_scale_scales_the_sprites_too() {
    let p = Project::new("particle-scale");
    particle_scene(&p, 50.0, "0 0 0");
    // unscaled, a sprite covers about 6 px around the centre pixel 240, 135 at this output size
    let scene = |scale: &str| {
        format!(
            r#"{{"id":20,"name":"sparks","particle":"particles/synth.json","origin":"960 540 0","scale":"{scale}","angles":"0 0 0","visible":true}}"#
        )
    };
    p.scene(&scene("1 1 1"));
    let Some(img) = render(&p.0, 1.0) else { return };
    assert!(near(px(&img, 236, 135), [255, 0, 0]), "unscaled: {:?}", px(&img, 236, 135));
    assert!(near(px(&img, 240, 139), [255, 0, 0]), "unscaled: {:?}", px(&img, 240, 139));

    // half the size in both directions: the sprite no longer reaches 4 px from its centre
    p.scene(&scene("0.5 0.5 1"));
    let img = render(&p.0, 1.0).unwrap();
    assert!(near(px(&img, 240, 135), [255, 0, 0]), "half scale, centre: {:?}", px(&img, 240, 135));
    assert!(near(px(&img, 236, 135), [0, 0, 0]), "half scale, left: {:?}", px(&img, 236, 135));
    assert!(near(px(&img, 240, 139), [0, 0, 0]), "half scale, below: {:?}", px(&img, 240, 139));

    // squashed: twice as wide, half as tall
    p.scene(&scene("2 0.5 1"));
    let img = render(&p.0, 1.0).unwrap();
    assert!(near(px(&img, 250, 135), [255, 0, 0]), "wide: {:?}", px(&img, 250, 135));
    assert!(near(px(&img, 240, 139), [0, 0, 0]), "flat: {:?}", px(&img, 240, 139));
}

#[test]
fn spanned_outputs_show_their_share_of_one_picture() {
    let p = Project::new("span");
    p.scene(&image_object(""));
    let ctx = match Context::new(&ContextOptions { validation: true, device_hint: None, ..Default::default() }) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipping, no Vulkan: {e}");
            return;
        }
    };
    let vfs = Vfs::for_project(&p.0, None).unwrap();
    let w = Wallpaper::load_with(&vfs, &p.0, &[]).unwrap();
    let mut r = Renderer::new(&ctx, &vfs, &w, &RenderOptions { output_size: (480, 270), ..Default::default() }).unwrap();
    r.set_output(480, 270, Scaling::Stretch);
    let whole = r.screenshot(0.0, 480, 270, Scaling::Stretch).unwrap();
    // two outputs side by side, the left one 200 wide and the right one 280 wide, together covering the canvas
    let canvas = (480, 270);
    let left = r.screenshot_region(0.0, 200, 270, Scaling::Stretch, Some((canvas, (0, 0)))).unwrap();
    let right = r.screenshot_region(0.0, 280, 270, Scaling::Stretch, Some((canvas, (200, 0)))).unwrap();
    drop(r);
    assert_eq!(ctx.validation_errors(), 0, "{:?}", ctx.validation_log());
    for (img, x0) in [(&left, 0u32), (&right, 200)] {
        for (x, y) in [(10, 10), (150, 100), (190, 160), (60, 250)] {
            let (a, b) = (px(img, x, y), px(&whole, x + x0, y));
            assert!(near(a, b), "output at x {x0}: pixel {x},{y} is {a:?} but the whole picture has {b:?}");
        }
    }
    // the red quadrant ends at canvas x 240, which is 40 px into the right output: still red at 20, green at 60
    assert!(near(px(&right, 20, 110), [255, 0, 0]), "{:?}", px(&right, 20, 110));
    assert!(near(px(&right, 60, 110), [0, 255, 0]), "{:?}", px(&right, 60, 110));
}

/// A `genericropeparticle` written for this test (the real one ships with Wallpaper Engine): a ribbon quad from the
/// start to the end point, `size` wide, in the particle's colour.
const ROPE_VERT: &str = "attribute vec4 a_PositionVec4;\nattribute vec4 a_TexCoordVec4;\nattribute vec4 a_TexCoordVec4C1;\n\
                         attribute vec4 a_TexCoordVec4C2;\nattribute vec4 a_TexCoordVec4C3;\nattribute vec2 a_TexCoordC4;\n\
                         attribute vec4 a_Color;\nuniform mat4 g_ModelViewProjectionMatrix;\nvarying vec4 v_Color;\n\
                         void main() {\n vec3 s = a_PositionVec4.xyz;\n vec3 e = a_TexCoordVec4.xyz;\n vec3 d = normalize(e - s);\n\
                         vec3 right = vec3(-d.y, d.x, 0.0);\n\
                         vec3 p = mix(s, e, a_TexCoordC4.y) + right * (a_TexCoordC4.x * 2.0 - 1.0) * a_PositionVec4.w * 0.5;\n\
                         gl_Position = mul(vec4(p, 1.0), g_ModelViewProjectionMatrix);\n v_Color = a_Color;\n}\n";

/// One red particle every second flying right at 400 units/s, drawn by the given renderer.
fn rope_scene(p: &Project, renderer: &str) {
    p.write("shaders/synthparticle.vert", PARTICLE_VERT);
    p.write("shaders/synthparticle.frag", PARTICLE_FRAG);
    p.write("shaders/genericropeparticle.vert", ROPE_VERT);
    p.write("shaders/genericropeparticle.frag", PARTICLE_FRAG);
    p.write(
        "materials/synthparticle.json",
        r#"{"passes":[{"shader":"synthparticle","blending":"normal","cullmode":"nocull","depthtest":"disabled","depthwrite":"disabled"}]}"#,
    );
    p.write(
        "particles/synth.json",
        format!(
            r#"{{"material":"materials/synthparticle.json","maxcount":1000,
                "emitter":[{{"id":1,"name":"sphererandom","rate":1,"distancemin":0,"distancemax":0,"directions":"1 1 0"}}],
                "initializer":[
                  {{"id":2,"name":"lifetimerandom","min":100,"max":100}},
                  {{"id":3,"name":"sizerandom","min":40,"max":40}},
                  {{"id":4,"name":"colorrandom","min":"255 0 0","max":"255 0 0"}},
                  {{"id":5,"name":"velocityrandom","min":"400 0 0","max":"400 0 0"}}],
                "operator":[{{"id":6,"name":"movement"}}],
                "renderer":[{renderer}]}}"#
        ),
    );
    p.scene(
        r#"{"id":20,"name":"rope","particle":"particles/synth.json","origin":"560 540 0","scale":"1 1 1","angles":"0 0 0","visible":true}"#,
    );
}

#[test]
fn a_ropetrail_draws_the_history_of_each_particle() {
    let p = Project::new("ropetrail");
    // At 2.2 s the particle born at 1 s has flown 480 units and the next one is just leaving; a trail of one second
    // (4 snapshots) reaches 400 units back from each. The scene is 1920 wide and the output 480, and the emitter sits
    // at scene x 560 (pixel 140): the older particle is at pixel 260, the trail behind it down to pixel 160.
    rope_scene(&p, r#"{"id":7,"name":"ropetrail","length":1.0,"segments":4}"#);
    let Some(trail) = render(&p.0, 2.2) else { return };
    for x in [200, 240, 255] {
        assert!(near(px(&trail, x, 135), [255, 0, 0]), "ribbon at pixel {x}: {:?}", px(&trail, x, 135));
    }
    // nothing beyond the head or behind the end of the trail
    assert!(near(px(&trail, 300, 135), [0, 0, 0]), "past the head: {:?}", px(&trail, 300, 135));
    assert!(near(px(&trail, 100, 135), [0, 0, 0]), "behind the trail: {:?}", px(&trail, 100, 135));
    // the same particle as a plain sprite is only a 10 pixel square at its head
    rope_scene(&p, r#"{"id":7,"name":"sprite"}"#);
    let sprite = render(&p.0, 2.2).unwrap();
    assert!(near(px(&sprite, 200, 135), [0, 0, 0]), "no ribbon for a sprite: {:?}", px(&sprite, 200, 135));
    assert!((230..300).any(|x| near(px(&sprite, x, 135), [255, 0, 0])), "the head is somewhere near pixel 260");
}

/// A video wallpaper (a generated clip, needs ffmpeg) fills the output: left half red, right half blue.
#[test]
fn a_video_wallpaper_fills_the_output_with_its_frames() {
    let p = Project::new("video");
    let clip = p.0.join("clip.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "color=c=red:s=64x36:r=25:d=1", "-f", "lavfi", "-i", "color=c=blue:s=64x36:r=25:d=1"])
        .args(["-filter_complex", "[0][1]hstack,crop=64:36:32:0,format=yuv420p", "-y"])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("skipping, no ffmpeg");
        return;
    }
    p.write("project.json", r#"{"type":"video","file":"clip.mp4","title":"synthetic video"}"#);
    // the shader every video scene uses (Wallpaper Engine's own is not needed for this)
    p.write("shaders/genericimage2.vert", VERT);
    p.write(
        "shaders/genericimage2.frag",
        "uniform sampler2D g_Texture0;\nvarying vec2 v_TexCoord;\nvoid main() {\n gl_FragColor = texSample2D(g_Texture0, v_TexCoord);\n}\n",
    );
    let Some(img) = render(&p.0, 0.0) else { return };
    // half red, half blue (hstack of two 64x36 clips cropped 32 px in: red 32 px, blue 32 px)
    assert!(px(&img, 100, 135)[0] > 200 && px(&img, 100, 135)[2] < 60, "left: {:?}", px(&img, 100, 135));
    assert!(px(&img, 380, 135)[2] > 200, "right: {:?}", px(&img, 380, 135));
}
