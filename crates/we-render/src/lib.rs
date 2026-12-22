//! Vulkan renderer for Wallpaper Engine scenes.

pub mod gpu;
mod parallax;
pub mod particles;
mod pgpu;
pub mod plan;
pub mod present;
pub mod puppet;
mod rope;
mod scripting;
pub mod text;
pub mod textures;
mod uniforms;
pub mod video;
pub use present::Presenter;
pub use we_script::CursorKind;

use ash::vk;
use glam::camera::rh::proj::opengl;
use glam::{Mat4, Vec2};
use gpu::*;
use plan::*;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use textures::TextureStore;
use uniforms::{write_uniform, Frame};
use we_gpu::Context;
use we_scene::{Blending, Content, Culling, Properties, Vfs, Wallpaper};
use we_shader::{compile_program_cached, Program, ShaderSource};

pub use plan::PlanOptions;

const FBO_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const CLAMP_FLAG: u32 = we_formats::tex::flags::CLAMP_UVS;

/// Descriptor set layout of every program: binding 0 is the vertex stage's uniform buffer, 1 the fragment stage's, and
/// the samplers follow (`g_TextureN` at `FIRST_SAMPLER_BINDING + N`).
const VERTEX_UBO_BINDING: u32 = 0;
const FRAGMENT_UBO_BINDING: u32 = 1;
const FIRST_SAMPLER_BINDING: u32 = 2;
/// `.tex` format ids of two-channel and one-channel textures, which the shaders select with `TEX0FORMAT`.
const TEX_FORMAT_RG88: u32 = 8;
const TEX_FORMAT_R8: u32 = 9;
/// Timestamp queries a frame can record (two per timed draw) when `WE_DEBUG_GPU` is set.
const TIMESTAMP_QUERIES: u32 = 1024;

/// Adapts the scene VFS to the shader compiler (including upstream's `zcompat` redirect
/// for `shaders/workshop/<id>/<file>`).
pub struct VfsShaders<'v>(pub &'v Vfs);

impl ShaderSource for VfsShaders<'_> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        if let Some(rest) = path.strip_prefix("shaders/workshop/") {
            if let Some((id, file)) = rest.split_once('/') {
                if let Ok(b) = self.0.read(&format!("zcompat/scene/shaders/{id}/{file}")) {
                    return Some(b);
                }
            }
        }
        self.0.read(path).ok()
    }
}

/// How the scene is mapped onto the output (mirrors upstream's `--scaling`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scaling {
    Stretch,
    Fill,
    Fit,
    #[default]
    Default,
}

/// What the output samples outside the scene (mirrors upstream's `--clamp`; it only shows when the scaling leaves
/// part of the output uncovered, e.g. `fit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Clamp {
    /// Repeat the edge pixels.
    #[default]
    Edge,
    /// Black.
    Border,
    /// Tile the scene.
    Repeat,
}

impl Clamp {
    fn tex_flags(self) -> u32 {
        match self {
            Self::Edge => we_formats::tex::flags::CLAMP_UVS,
            Self::Border => we_formats::tex::flags::CLAMP_UVS_BORDER,
            Self::Repeat => 0,
        }
    }
}

/// UV rectangle `(u0, u1, v_top, v_bottom)` (v measured top-down in scene memory) that the
/// output viewport samples; port of upstream `WallpaperState::updateTextureUVs`.
pub fn present_uvs(mode: Scaling, vw: f32, vh: f32, pw: f32, ph: f32) -> [f32; 4] {
    let mut u = (0.0f32, 1.0f32);
    let mut v = (0.0f32, 1.0f32);
    let update_us = |u: &mut (f32, f32), pw: f32, ph: f32| {
        let new_w = (vh / ph * pw).trunc();
        let c = new_w / 2.0;
        let vc = vw / 2.0;
        *u = ((c - vc) / new_w, (c + vc) / new_w);
    };
    let update_vs = |v: &mut (f32, f32), pw: f32, ph: f32| {
        let new_h = (vw / pw * ph).trunc();
        let c = new_h / 2.0;
        let vc = vh / 2.0;
        *v = ((c - vc) / new_h, (c + vc) / new_h);
    };
    match mode {
        Scaling::Stretch => {}
        Scaling::Fill | Scaling::Fit => {
            let m1 = vw / pw;
            let m2 = vh / ph;
            let m = if mode == Scaling::Fill { m1.max(m2) } else { m1.min(m2) };
            let (spw, sph) = ((pw * m).trunc(), (ph * m).trunc());
            if spw != vw {
                update_us(&mut u, spw, sph);
            } else if sph != vh {
                update_vs(&mut v, spw, sph);
            }
        }
        Scaling::Default => {
            if (vh > vw && pw >= ph) || (vw > vh && ph > pw) {
                update_us(&mut u, pw, ph);
            }
            if (vw > vh && pw >= ph) || (vh > vw && ph > pw) {
                update_vs(&mut v, pw, ph);
            }
            // Upstream fits the width of a scene that is wider than the output and fills the empty bands above and
            // below by repeating the scene's edge rows, which shows as streaks. Here such a scene is cropped at the
            // sides instead (as `fill`); a scene that is taller than the output keeps upstream's fit.
            if v.0.min(v.1) < -1e-4 || v.0.max(v.1) > 1.0 + 1e-4 {
                return present_uvs(Scaling::Fill, vw, vh, pw, ph);
            }
        }
    }
    [u.0, u.1, v.0, v.1]
}

/// The part of the UV rectangle `uv` (see [`present_uvs`]) that lies over the pixel rectangle `offset`/`size` of a
/// `canvas`: an output showing its share of a wallpaper spanned across several outputs.
pub fn region_uvs(uv: [f32; 4], canvas: (u32, u32), offset: (u32, u32), size: (u32, u32)) -> [f32; 4] {
    let (cw, ch) = (canvas.0.max(1) as f32, canvas.1.max(1) as f32);
    let (x0, x1) = (offset.0 as f32 / cw, (offset.0 + size.0) as f32 / cw);
    let (y0, y1) = (offset.1 as f32 / ch, (offset.1 + size.1) as f32 / ch);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    [lerp(uv[0], uv[1], x0), lerp(uv[0], uv[1], x1), lerp(uv[2], uv[3], y0), lerp(uv[2], uv[3], y1)]
}

/// Settings for [`Renderer::new`].
#[derive(Clone)]
pub struct RenderOptions {
    pub overrides: Vec<(String, String)>,
    pub output_size: (u32, u32),
    pub base_only: bool,
    pub only_object: Option<i32>,
    pub skip_objects: Vec<i32>,
    pub skip_effects: Vec<i32>,
    pub no_particles: bool,
    /// Internal FBO resolution multiplier (1.0 = scene resolution, 0 = auto: match the output).
    pub render_scale: f32,
    /// Ignore the scene's camera parallax (upstream's `--disable-parallax`).
    pub disable_parallax: bool,
    /// File that keeps the scripts' `localStorage` between runs.
    pub storage: Option<std::path::PathBuf>,
    /// The audio engine, for audio-reactive effects and scripts (`None`: they see silence).
    pub audio: Option<we_audio::Audio>,
    /// Name under which the sounds of this renderer were given to the audio engine (what script commands address).
    pub audio_key: String,
    /// The media engine, for `$mediaThumbnail` and the media events of scripts (`None`: nothing is playing).
    pub media: Option<we_media::Media>,
    /// Directory of the compiled-shader cache (`None`: compile every time).
    pub shader_cache: Option<std::path::PathBuf>,
    /// The directory of the project, where a video wallpaper's file is.
    pub project_dir: Option<std::path::PathBuf>,
    /// ffmpeg `-hwaccel` for video wallpapers (`None`: `auto`).
    pub hwdec: Option<String>,
}

impl RenderOptions {
    /// The FBO resolution multiplier for content of `w`x`h`: `render_scale`, or with auto (0) never more than the output
    /// needs (cover scaling).
    pub(crate) fn scale_for(&self, w: u32, h: u32) -> f32 {
        if self.render_scale > 0.0 {
            self.render_scale.min(1.0)
        } else {
            let r = (self.output_size.0 as f32 / w as f32).max(self.output_size.1 as f32 / h as f32);
            r.clamp(0.25, 1.0)
        }
    }
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            overrides: vec![],
            output_size: (1920, 1080),
            base_only: false,
            only_object: None,
            skip_objects: vec![],
            skip_effects: vec![],
            no_particles: false,
            render_scale: 1.0,
            disable_parallax: false,
            storage: None,
            audio: None,
            audio_key: String::new(),
            media: None,
            shader_cache: None,
            project_dir: None,
            hwdec: None,
        }
    }
}

struct ProgramGpu {
    name: String,
    program: Program,
    set_layout: vk::DescriptorSetLayout,
    pipe_layout: vk::PipelineLayout,
    vs: vk::ShaderModule,
    fs: vk::ShaderModule,
    /// Every sampler in either stage.
    samplers: Vec<SamplerSlot>,
    /// Reads `g_AudioSpectrum*`.
    audio: bool,
}

/// A sampler of a program.
struct SamplerSlot {
    /// Binding in the descriptor set (2 + `slot`; 0 and 1 are the uniform buffers).
    binding: u32,
    /// The `g_TextureN` index.
    slot: u32,
    /// Texture the shader names for this slot when the material binds nothing.
    default_texture: Option<String>,
}

#[derive(Clone)]
enum Src<'c> {
    File(Rc<GpuImage<'c>>),
    Fbo(usize),
    White,
    /// The cover of the playing media: 0 current (`$mediaThumbnail`), 1 previous (`$mediaPreviousThumbnail`).
    Media(usize),
}

/// What makes two pipelines the same: the program (by address) and the fixed-function state that varies.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    program: usize,
    blending: u8,
    culling: u8,
    mask_alpha: bool,
    scene_space: bool,
}

/// The caches of one [`Renderer::prepare`]: programs by shader and combos, textures by name.
#[derive(Default)]
struct Caches<'c> {
    programs: HashMap<String, Result<Rc<ProgramGpu>>>,
    textures: HashMap<String, Option<Rc<GpuImage<'c>>>>,
}

/// What one sampler of a draw reads.
#[derive(Clone)]
struct SamplerSource<'c> {
    binding: u32,
    slot: u32,
    source: Src<'c>,
}

struct PreparedPass<'c> {
    /// Index in the image plan's pass list the pass was prepared from.
    plan_pass: usize,
    prog: Rc<ProgramGpu>,
    pipeline: vk::Pipeline,
    /// Index in `Renderer::fbos` of the render target.
    draw_to: usize,
    sources: Vec<SamplerSource<'c>>,
    pass: Rc<plan::PassPlan>,
}

/// The passes of one combination of script-toggled effects.
struct PassVariant<'c> {
    effect_mask: u32,
    passes: Vec<PreparedPass<'c>>,
}

/// The bind-pose mesh of a puppet image, drawn by its copy pass instead of the quad.
struct PuppetBuffers<'c> {
    positions: Buffer<'c>,
    texcoords: Buffer<'c>,
    /// `u16` indices.
    indices: Buffer<'c>,
    index_count: u32,
}

struct PreparedImage<'c> {
    plan: usize,
    /// The passes drawn now (the combination of visible effects in `effect_mask`).
    passes: Vec<PreparedPass<'c>>,
    /// The other combinations of script-toggled effects.
    variants: Vec<PassVariant<'c>>,
    effect_mask: u32,
    copy_pos: Buffer<'c>,
    copy_uv: Buffer<'c>,
    scene_pos: Buffer<'c>,
    puppet: Option<PuppetBuffers<'c>>,
    /// Per-frame clip-space override of the plan's screen MVP (children attached to a puppet bone).
    mvp_screen: Option<Mat4>,
    /// Script-placed geometry/MVP (before attachment transforms); `None` = as planned.
    base_pos: [[f32; 3]; 6],
    base_mvp: Option<Mat4>,
    hidden: bool,
    alpha: Option<f32>,
    color: Option<[f32; 3]>,
}

/// What recording a frame took, for the debug output.
#[derive(Default)]
struct RecordedScene {
    /// Time spent recording the image passes / the particle systems.
    image_time: std::time::Duration,
    particle_time: std::time::Duration,
    /// A name for each timestamp pair written (`WE_DEBUG_GPU`).
    gpu_spans: Vec<String>,
}

/// What the renderer built (or had to skip) while loading.
#[derive(Debug, Default)]
pub struct Stats {
    pub images_total: usize,
    pub images_rendered: usize,
    pub images_skipped: Vec<String>,
    pub particles_rendered: usize,
    pub particles_skipped: Vec<String>,
    pub passes: usize,
}

/// Renders one scene into an offscreen scene buffer, which a [`Presenter`] then maps onto an output.
pub struct Renderer<'c> {
    ctx: &'c Context,
    pub plan: Rc<ScenePlan>,
    samplers: Samplers,
    fbos: Vec<GpuImage<'c>>,
    fbo_names: HashMap<String, usize>,
    scene_fbo: usize,
    snapshot: usize,
    white: Rc<GpuImage<'c>>,
    images: Vec<PreparedImage<'c>>,
    /// The plan's draw order as indices into `images` and `particles`.
    drawn: Vec<Item>,
    particles: Vec<pgpu::PreparedParticle<'c>>,
    texts: Vec<(text::TextObject, Option<Rc<GpuImage<'c>>>)>,
    video: Option<video::VideoLayer<'c>>,
    file_textures: Vec<Rc<GpuImage<'c>>>,
    programs: Vec<Rc<ProgramGpu>>,
    pipelines: Vec<vk::Pipeline>,
    /// Pipelines by (program, blending, culling, mask alpha, scene space), so that variants share them.
    pipeline_cache: HashMap<PipelineKey, vk::Pipeline>,
    pass_pos: Buffer<'c>,
    pass_uv: Buffer<'c>,
    ones: Buffer<'c>,
    /// Descriptor pools of one frame's sets: a small one first, more only if a scene needs them (drivers reserve host
    /// memory in proportion to the declared size). `pool_at` is the one being filled.
    pools: Vec<vk::DescriptorPool>,
    pool_at: usize,
    ubo: Buffer<'c>,
    ubo_off: usize,
    cmd_pool: vk::CommandPool,
    props: Properties,
    pub stats: Stats,
    /// `WE_DEBUG_TIMING`: log where the time of a frame goes.
    timing: bool,
    /// `WE_DEBUG_MAX_PASS`: draw at most this many passes of every image.
    debug_max_pass: Option<usize>,
    /// `WE_DEBUG_AUDIO`: print the spectrum peaks once a second.
    debug_audio: bool,
    frame_cb: vk::CommandBuffer,
    frame_fence: vk::Fence,
    ts_pool: Option<vk::QueryPool>,
    render_scale: f32,
    script: Option<scripting::ScriptState>,
    last_script_time: f32,
    parallax: parallax::Parallax,
    audio: Option<we_audio::Audio>,
    audio_key: String,
    spectrum: Option<we_audio::SpectrumReader>,
    /// Latest (smoothed) spectrum, once something asked for it.
    bands: Option<we_audio::Bands>,
    wants_audio: bool,
    last_audio: f32,
    media: Option<we_media::Media>,
    shader_cache: Option<std::path::PathBuf>,
    present_clamp: Clamp,
    media_watch: Option<we_media::Watcher>,
    media_tex: [Option<Rc<GpuImage<'c>>>; 2],
    media_event: Option<we_script::MediaEvent>,
    /// A pass samples `$mediaThumbnail` / `$mediaPreviousThumbnail`.
    wants_media: bool,
    anims: HashMap<(i32, String), scripting::AnimPlayer>,
    /// What scripts last returned for an effect's shader constants, by (effect id, constant name).
    script_constants: HashMap<(i32, String), Vec<f64>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VLayout {
    Image,
    ParticleSprite,
    /// Per-vertex records of the rope ribbon ([`rope::ROPE_FLOATS`] floats).
    ParticleRope,
}

/// One record per particle (instance): pos(3) texcoord.zw(2) color(4) texcoord_c1(4) texcoord_c2(2).
const SPRITE_FLOATS: usize = 15;
const SPRITE_STRIDE: u32 = (SPRITE_FLOATS * 4) as u32;

/// Log what the planner made of the scene (`RUST_LOG=info`).
fn log_plan(plan: &ScenePlan) {
    for i in &plan.images {
        let p0 = glam::Vec4::new(i.geometry.scene_pos[0][0], i.geometry.scene_pos[0][1], 0.0, 1.0);
        let p3 = glam::Vec4::new(i.geometry.scene_pos[5][0], i.geometry.scene_pos[5][1], 0.0, 1.0);
        log::info!(
            "image {} '{}' size {:?} base {:?} scene_pos {:?}..{:?} clip {:?}..{:?} color {:?} alpha {} brightness {}",
            i.id,
            i.name,
            i.size,
            i.base_texture,
            i.geometry.scene_pos[0],
            i.geometry.scene_pos[5],
            i.mvp_screen * p0,
            i.mvp_screen * p3,
            i.color,
            i.alpha,
            i.brightness
        );
        for p in &i.passes {
            log::info!(
                "  pass {} {:?} -> {} (input {}) blend {:?} combos {:?} textures {:?}",
                p.shader,
                p.space,
                p.draw_to,
                p.input,
                p.blending,
                p.combos,
                p.textures
            );
        }
    }
}

fn fbo_key(scope: &str, name: &str) -> String {
    format!("{scope}|{name}")
}

impl<'c> Renderer<'c> {
    /// Build the renderer for a scene wallpaper: plan the passes, compile shaders and upload textures. Other wallpaper
    /// types are rejected.
    pub fn new(ctx: &'c Context, vfs: &Vfs, w: &Wallpaper, opts: &RenderOptions) -> Result<Self> {
        match &w.content {
            Content::Scene(_) => Self::build(ctx, vfs, w, opts, None),
            Content::Video(file) => {
                let dir = opts.project_dir.as_deref().ok_or("a video wallpaper needs the project directory")?;
                let path = dir.join(file);
                let info = we_video::probe(&path)?;
                let synth = video::scene_wallpaper(vfs, w, info)?;
                Self::build(ctx, vfs, &synth, opts, Some(video::Source { path, info }))
            }
            Content::Web(_) => Err("web wallpapers are not supported yet".into()),
        }
    }

    /// Rasterise the initial string of every text object (the planner reads texture sizes, so before planning).
    fn load_text_objects(
        vfs: &Vfs,
        w: &Wallpaper,
        scene: &we_scene::Scene,
        store: &mut TextureStore,
    ) -> Vec<(text::TextObject, Option<Rc<GpuImage<'c>>>)> {
        let mut texts = vec![];
        for object in &scene.objects {
            let we_scene::ObjectKind::Image(image) = &object.kind else { continue };
            let Some(raw) = &image.text else { continue };
            let text = text::TextObject::new(vfs, &w.properties, object.id, raw);
            store.insert(&text.texture, text.bitmap());
            texts.push((text, None));
        }
        texts
    }

    /// The command pool, command buffer and fence a frame is recorded and submitted with.
    fn create_frame_commands(ctx: &Context) -> Result<(vk::CommandPool, vk::CommandBuffer, vk::Fence)> {
        let d = &ctx.device;
        let pool = unsafe {
            d.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(ctx.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
        }
        .map_err(vkerr)?;
        let cb = unsafe {
            d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1),
            )
        }
        .map_err(vkerr)?[0];
        let fence = unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }.map_err(vkerr)?;
        Ok((pool, cb, fence))
    }

    fn build(ctx: &'c Context, vfs: &Vfs, w: &Wallpaper, opts: &RenderOptions, video: Option<video::Source>) -> Result<Self> {
        let Content::Scene(scene) = &w.content else {
            return Err("only scene wallpapers are supported by the renderer".into());
        };
        let mut store = TextureStore::new(vfs);
        let popts = PlanOptions {
            props: &w.properties,
            skip_effects: opts.skip_effects.clone(),
            base_only: opts.base_only,
            only_object: opts.only_object,
            skip_objects: opts.skip_objects.clone(),
            no_particles: opts.no_particles,
            output_size: opts.output_size,
        };
        let texts = Self::load_text_objects(vfs, w, scene, &mut store);
        if let Some(v) = &video {
            let (tw, th) = video::target_size(v.info, opts);
            store.insert(video::TEXTURE, video::blank(tw, th));
        }
        let plan = plan::build(scene, &mut store, &popts);
        let render_scale = opts.scale_for(plan.width, plan.height);
        log::info!("render scale {render_scale:.3}");
        log::info!("scene {}x{} clear {:?}", plan.width, plan.height, plan.clear);
        log_plan(&plan);

        let mut samplers = Samplers::default();
        let white_dec = textures::Decoded::rgba8(1, 1, vec![255; 4]);
        let white = Rc::new(upload_texture(ctx, &mut samplers, &white_dec, "white")?);

        let d = &ctx.device;
        let pool = new_descriptor_pool(d)?;
        let (cmd_pool, frame_cb, frame_fence) = Self::create_frame_commands(ctx)?;

        let plan_rc = Rc::new(plan);
        let mut r = Self {
            ctx,
            plan: plan_rc.clone(),
            samplers,
            fbos: vec![],
            fbo_names: HashMap::new(),
            scene_fbo: 0,
            snapshot: 0,
            white,
            images: vec![],
            drawn: vec![],
            particles: vec![],
            texts,
            video: None,
            frame_cb,
            frame_fence,
            render_scale,
            script: scripting::ScriptState::new(scene, &plan_rc, &w.properties, opts.output_size, opts.storage.clone()),
            last_script_time: 0.0,
            audio: opts.audio.clone(),
            audio_key: opts.audio_key.clone(),
            spectrum: None,
            bands: None,
            wants_audio: false,
            last_audio: 0.0,
            media: opts.media.clone(),
            shader_cache: opts.shader_cache.clone(),
            present_clamp: Clamp::default(),
            media_watch: None,
            media_tex: [None, None],
            media_event: None,
            wants_media: false,
            anims: HashMap::new(),
            script_constants: HashMap::new(),
            parallax: parallax::Parallax::new(
                !opts.disable_parallax && scene.camera.parallax_enabled.resolve(&w.properties).as_bool(),
                scene.camera.parallax_amount.resolve(&w.properties).as_f32(),
                scene.camera.parallax_mouse_influence.resolve(&w.properties).as_f32(),
                scene.camera.parallax_delay.resolve(&w.properties).as_f32(),
                plan_rc.width as f32,
                opts.output_size,
            ),
            ts_pool: if std::env::var_os("WE_DEBUG_GPU").is_some() {
                unsafe {
                    d.create_query_pool(
                        &vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(TIMESTAMP_QUERIES),
                        None,
                    )
                    .ok()
                }
            } else {
                None
            },
            file_textures: vec![],
            programs: vec![],
            pipelines: vec![],
            pipeline_cache: HashMap::new(),
            pass_pos: Self::vbuf(ctx, &PASS_POS.concat())?,
            pass_uv: Self::vbuf(ctx, &PASS_UV.concat())?,
            ones: Self::vbuf(ctx, &[1.0; 4])?,
            pools: vec![pool],
            pool_at: 0,
            ubo: Buffer::new(ctx, 16 * 1024 * 1024, vk::BufferUsageFlags::UNIFORM_BUFFER, gpu_allocator::MemoryLocation::CpuToGpu, "ubo")?,
            ubo_off: 0,
            cmd_pool,
            props: w.properties.clone(),
            stats: Stats::default(),
            timing: std::env::var_os("WE_DEBUG_TIMING").is_some(),
            debug_max_pass: std::env::var("WE_DEBUG_MAX_PASS").ok().and_then(|s| s.parse().ok()),
            debug_audio: std::env::var_os("WE_DEBUG_AUDIO").is_some(),
        };
        r.create_scene_fbos()?;
        let video_texture = r.prepare(vfs, &mut store)?;
        if let Some(source) = video {
            match video_texture {
                Some(texture) => r.video = Some(video::VideoLayer::open(ctx, &source, opts, texture)?),
                None => log::warn!("the video texture could not be created, the video is not played"),
            }
        }
        Ok(r)
    }

    fn vbuf(ctx: &'c Context, data: &[f32]) -> Result<Buffer<'c>> {
        let bytes: Vec<u8> = data.iter().flat_map(|f| f.to_le_bytes()).collect();
        let b =
            Buffer::new(ctx, bytes.len() as u64, vk::BufferUsageFlags::VERTEX_BUFFER, gpu_allocator::MemoryLocation::CpuToGpu, "vertices")?;
        b.write(0, &bytes);
        Ok(b)
    }

    /// Skins animated puppet meshes for `time` and re-positions the objects attached to one of
    /// their bones.
    fn update_puppets(&mut self, time: f32) {
        let plan = self.plan.clone();
        // skin matrices of every animated puppet, by object id
        let mut skins: HashMap<i32, Vec<Mat4>> = HashMap::new();
        for prepared in self.images.iter() {
            let image = &plan.images[prepared.plan];
            let (Some(puppet), Some(buffers)) = (&image.puppet, &prepared.puppet) else { continue };
            if !puppet.is_animated() || image.layers.is_empty() {
                continue;
            }
            let matrices = puppet.skin_matrices(&image.layers, time);
            puppet.mesh.skinned_image_space((image.size.x, image.size.y), &matrices, buffers.positions.mapped_f32());
            skins.insert(image.id, matrices);
        }
        if skins.is_empty() {
            return;
        }
        for prepared in self.images.iter_mut() {
            let image = &plan.images[prepared.plan];
            prepared.mvp_screen = prepared.base_mvp;
            let (Some(parent_id), Some(attachment)) = (image.parent, &image.attachment) else { continue };
            let Some(parent_skin) = skins.get(&parent_id) else { continue };
            let Some(parent) = plan.images.iter().find(|x| x.id == parent_id) else { continue };
            let Some(bone) = parent.puppet.as_ref().and_then(|p| p.attachment_bone(attachment)) else { continue };
            let Some(skin) = parent_skin.get(bone) else { continue };
            // clip-space transform that moves a point like the parent's mesh moves at that bone
            let geometry = &parent.geometry;
            let (width, height) = (parent.size.x, parent.size.y);
            let (left, top, right, bottom) =
                (geometry.scene_pos[0][0], geometry.scene_pos[0][1], geometry.scene_pos[5][0], geometry.scene_pos[5][1]);
            // image space -> scene space (the quad's corners correspond to the image rectangle)
            let image_to_scene = Mat4::from_translation(glam::Vec3::new(left, top + (bottom - top), 0.0))
                * Mat4::from_scale(glam::Vec3::new((right - left) / width, -(bottom - top) / height, 1.0));
            let image_to_clip = parent.mvp_screen * image_to_scene;
            // puppet space -> image space
            let puppet_to_image =
                Mat4::from_translation(glam::Vec3::new(width / 2.0, height / 2.0, 0.0)) * Mat4::from_scale(glam::Vec3::new(1.0, -1.0, 1.0));
            let bone_motion_in_image = puppet_to_image * *skin * puppet_to_image.inverse();
            let bone_motion = image_to_clip * bone_motion_in_image * image_to_clip.inverse();
            // The object's origin is measured from the attachment point, so first move it from the parent's origin to
            // the point's bind position, then let the bone's motion carry it.
            let to_attachment_point = parent.puppet.as_ref().and_then(|p| p.attachment_bind_position(attachment)).map(|point| {
                let clip = |v: glam::Vec3| {
                    let c = image_to_clip * puppet_to_image * v.extend(1.0);
                    glam::Vec2::new(c.x / c.w, c.y / c.w)
                };
                let offset = clip(point) - clip(glam::Vec3::ZERO);
                Mat4::from_translation(glam::Vec3::new(offset.x, offset.y, 0.0))
            });
            prepared.mvp_screen =
                Some(bone_motion * to_attachment_point.unwrap_or(Mat4::IDENTITY) * prepared.base_mvp.unwrap_or(image.mvp_screen));
        }
    }

    fn new_fbo(&mut self, key: String, name: &str, w: u32, h: u32, tex_flags: u32) -> Result<usize> {
        let (w, h) = if self.render_scale < 1.0 {
            (((w as f32 * self.render_scale).round() as u32).max(1), ((h as f32 * self.render_scale).round() as u32).max(1))
        } else {
            (w, h)
        };
        let sampler = self.samplers.get(self.ctx, tex_flags, false);
        let img = create_image(
            self.ctx,
            FBO_FORMAT,
            w.max(1),
            h.max(1),
            1,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
            sampler,
            name,
        )?;
        one_shot(self.ctx, |cb| unsafe {
            barrier(&self.ctx.device, cb, img.image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, 1);
            self.ctx.device.cmd_clear_color_image(
                cb,
                img.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue { float32: [0.0; 4] },
                &[color_range(1)],
            );
            barrier(&self.ctx.device, cb, img.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, 1);
        })?;
        img.layout.set(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.fbos.push(img);
        let id = self.fbos.len() - 1;
        self.fbo_names.insert(key, id);
        Ok(id)
    }

    fn create_scene_fbos(&mut self) -> Result<()> {
        let (w, h) = (self.plan.width, self.plan.height);
        self.scene_fbo = self.new_fbo(fbo_key("g", "_rt_FullFrameBuffer"), "scene", w, h, CLAMP_FLAG)?;
        self.snapshot = self.new_fbo(fbo_key("snap", "_rt_FullFrameBufferCopy"), "scene-copy", w, h, CLAMP_FLAG)?;
        let alias = self.scene_fbo;
        self.fbo_names.insert(fbo_key("g", "_rt_MipMappedFrameBuffer"), alias);
        let shadow = self.new_fbo(fbo_key("g", "_rt_shadowAtlas"), "shadowAtlas", w, h, CLAMP_FLAG)?;
        self.fbo_names.insert(fbo_key("g", "_alias_lightCookie"), shadow);
        self.new_fbo(fbo_key("g", "_rt_4FrameBuffer"), "4fb", w / 4, h / 4, CLAMP_FLAG)?;
        self.new_fbo(fbo_key("g", "_rt_8FrameBuffer"), "8fb", w / 8, h / 8, CLAMP_FLAG)?;
        self.new_fbo(fbo_key("g", "_rt_Bloom"), "bloom", w / 8, h / 8, CLAMP_FLAG)?;
        Ok(())
    }

    fn find_fbo(&self, img: i32, effect: Option<usize>, name: &str) -> Option<usize> {
        if let Some(e) = effect {
            if let Some(i) = self.fbo_names.get(&fbo_key(&format!("e{img}.{e}"), name)) {
                return Some(*i);
            }
        }
        self.fbo_names.get(&fbo_key(&format!("i{img}"), name)).or_else(|| self.fbo_names.get(&fbo_key("g", name))).copied()
    }

    fn file_texture(
        &mut self,
        store: &mut TextureStore,
        cache: &mut HashMap<String, Option<Rc<GpuImage<'c>>>>,
        name: &str,
    ) -> Option<Rc<GpuImage<'c>>> {
        if let Some(c) = cache.get(name) {
            return c.clone();
        }
        let img = store.get(name).and_then(|d| match upload_texture(self.ctx, &mut self.samplers, &d, name) {
            Ok(i) => Some(Rc::new(i)),
            Err(e) => {
                log::warn!("upload {name}: {e}");
                None
            }
        });
        cache.insert(name.to_string(), img.clone());
        img
    }

    fn program(
        &mut self,
        vfs: &Vfs,
        cache: &mut HashMap<String, Result<Rc<ProgramGpu>>>,
        shader: &str,
        combos: &BTreeMap<String, i32>,
    ) -> Result<Rc<ProgramGpu>> {
        let key = format!("{shader}|{combos:?}");
        if let Some(c) = cache.get(&key) {
            return c.clone();
        }
        let r = self.build_program(vfs, shader, combos).map(Rc::new);
        cache.insert(key, r.clone());
        r
    }

    fn build_program(&mut self, vfs: &Vfs, shader: &str, combos: &BTreeMap<String, i32>) -> Result<ProgramGpu> {
        self.build_program_src(&VfsShaders(vfs), shader, combos)
    }

    fn build_program_src(&mut self, src: &dyn ShaderSource, shader: &str, combos: &BTreeMap<String, i32>) -> Result<ProgramGpu> {
        let mut program =
            compile_program_cached(src, shader, combos, self.shader_cache.as_deref()).map_err(|e| format!("{shader}: {e}"))?;
        let d = &self.ctx.device;
        let mut bindings = vec![];
        if program.vertex.ubo_size > 0 {
            bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(VERTEX_UBO_BINDING)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX),
            );
        }
        if program.fragment.ubo_size > 0 {
            bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(FRAGMENT_UBO_BINDING)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT),
            );
        }
        // a sampler used by both stages is one binding
        let mut samplers: Vec<SamplerSlot> = vec![];
        for s in program.vertex.samplers.iter().chain(program.fragment.samplers.iter()) {
            let binding = FIRST_SAMPLER_BINDING + s.index;
            match samplers.iter_mut().find(|x| x.binding == binding) {
                Some(existing) => {
                    if existing.default_texture.is_none() {
                        existing.default_texture = s.default_texture.clone();
                    }
                }
                None => samplers.push(SamplerSlot { binding, slot: s.index, default_texture: s.default_texture.clone() }),
            }
        }
        for sampler in &samplers {
            bindings.push(
                vk::DescriptorSetLayoutBinding::default()
                    .binding(sampler.binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT),
            );
        }
        unsafe {
            let set_layout =
                d.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings), None).map_err(vkerr)?;
            let sl = [set_layout];
            let pipe_layout = d.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&sl), None).map_err(vkerr)?;
            let vs = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&program.vertex.spirv), None).map_err(vkerr)?;
            let fs = d.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&program.fragment.spirv), None).map_err(vkerr)?;
            // the modules hold the code: do not keep a second copy for the renderer's lifetime
            program.vertex.spirv = Vec::new();
            program.fragment.spirv = Vec::new();
            let audio =
                [&program.vertex, &program.fragment].iter().any(|s| s.uniforms.iter().any(|u| u.name.starts_with("g_AudioSpectrum")));
            Ok(ProgramGpu { name: shader.to_string(), program, set_layout, pipe_layout, vs, fs, samplers, audio })
        }
    }

    /// `scene_space`: the pass draws into the scene, whose quads wind the other way round than the buffer-to-buffer
    /// ones (the scene's y axis points the opposite way), so a front face means the opposite there.
    fn pipeline(&self, prog: &ProgramGpu, blending: Blending, cull: Culling, mask_alpha: bool, scene_space: bool) -> Result<vk::Pipeline> {
        self.pipeline_with(prog, blending, cull, mask_alpha, VLayout::Image, scene_space)
    }

    fn pipeline_with(
        &self,
        prog: &ProgramGpu,
        blending: Blending,
        cull: Culling,
        mask_alpha: bool,
        layout: VLayout,
        scene_space: bool,
    ) -> Result<vk::Pipeline> {
        we_gpu::set_debug_label(&format!("pipeline for {}", prog.name));
        let d = &self.ctx.device;
        let stages = [
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(prog.vs).name(c"main"),
            vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(prog.fs).name(c"main"),
        ];
        let has = |n: &str| prog.program.vertex.attributes.iter().any(|a| a.name == n);
        // the attributes of a particle layout that the shader reads, from a table of (name, byte offset, format) of
        // the interleaved vertex in binding 0
        let add_particle_attributes = |attrs: &mut Vec<vk::VertexInputAttributeDescription>, table: &[(&str, u32, vk::Format)]| {
            for &(name, offset, format) in table {
                if let (true, Some(location)) = (has(name), we_shader::attribute_location(name)) {
                    attrs.push(vk::VertexInputAttributeDescription::default().location(location).binding(0).offset(offset).format(format));
                }
            }
        };
        let mut binds = vec![];
        let mut attrs = vec![];
        match layout {
            VLayout::Image => {
                if has("a_Position") {
                    binds.push(vk::VertexInputBindingDescription::default().binding(0).stride(12).input_rate(vk::VertexInputRate::VERTEX));
                    attrs.push(vk::VertexInputAttributeDescription::default().location(0).binding(0).format(vk::Format::R32G32B32_SFLOAT));
                }
                if has("a_TexCoord") {
                    binds.push(vk::VertexInputBindingDescription::default().binding(1).stride(8).input_rate(vk::VertexInputRate::VERTEX));
                    attrs.push(vk::VertexInputAttributeDescription::default().location(1).binding(1).format(vk::Format::R32G32_SFLOAT));
                }
                // shaders such as `flat` read a vertex colour the quads do not carry: feed a constant white
                if let (true, Some(loc)) = (has("a_Color"), we_shader::attribute_location("a_Color")) {
                    binds.push(vk::VertexInputBindingDescription::default().binding(2).stride(0).input_rate(vk::VertexInputRate::VERTEX));
                    attrs.push(
                        vk::VertexInputAttributeDescription::default().location(loc).binding(2).format(vk::Format::R32G32B32A32_SFLOAT),
                    );
                }
            }
            VLayout::ParticleRope => {
                binds.push(
                    vk::VertexInputBindingDescription::default()
                        .binding(0)
                        .stride((rope::ROPE_FLOATS * 4) as u32)
                        .input_rate(vk::VertexInputRate::VERTEX),
                );
                add_particle_attributes(
                    &mut attrs,
                    &[
                        ("a_PositionVec4", 0, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordVec4", 16, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordVec4C1", 32, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordVec4C2", 48, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordVec4C3", 64, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordC4", 80, vk::Format::R32G32_SFLOAT),
                        ("a_Color", 88, vk::Format::R32G32B32A32_SFLOAT),
                    ],
                );
            }
            VLayout::ParticleSprite => {
                binds.push(
                    vk::VertexInputBindingDescription::default().binding(0).stride(SPRITE_STRIDE).input_rate(vk::VertexInputRate::INSTANCE),
                );
                add_particle_attributes(
                    &mut attrs,
                    &[
                        ("a_Position", 0, vk::Format::R32G32B32_SFLOAT),
                        ("a_TexCoordVec4", 12, vk::Format::R32G32_SFLOAT),
                        ("a_Color", 20, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordVec4C1", 36, vk::Format::R32G32B32A32_SFLOAT),
                        ("a_TexCoordC2", 52, vk::Format::R32G32_SFLOAT),
                    ],
                );
            }
        }
        let vi =
            vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&binds).vertex_attribute_descriptions(&attrs);
        let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let rs = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(if cull == Culling::Normal { vk::CullModeFlags::BACK } else { vk::CullModeFlags::NONE })
            .front_face(if scene_space { vk::FrontFace::CLOCKWISE } else { vk::FrontFace::COUNTER_CLOCKWISE })
            .depth_clamp_enable(layout != VLayout::Image && self.ctx.depth_clamp)
            .line_width(1.0);
        let ms = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
        use vk::BlendFactor as B;
        let (sf, df) = match blending {
            Blending::Translucent => (B::SRC_ALPHA, B::ONE_MINUS_SRC_ALPHA),
            Blending::Additive => (B::SRC_ALPHA, B::ONE),
            Blending::Normal => (B::ONE, B::ZERO),
        };
        let mask = if mask_alpha {
            vk::ColorComponentFlags::R | vk::ColorComponentFlags::G | vk::ColorComponentFlags::B
        } else {
            vk::ColorComponentFlags::RGBA
        };
        let att = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(true)
            .src_color_blend_factor(sf)
            .dst_color_blend_factor(df)
            .color_blend_op(vk::BlendOp::ADD)
            .src_alpha_blend_factor(sf)
            .dst_alpha_blend_factor(df)
            .alpha_blend_op(vk::BlendOp::ADD)
            .color_write_mask(mask)];
        let cb = vk::PipelineColorBlendStateCreateInfo::default().attachments(&att);
        let dyn_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dy = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
        let fmts = [FBO_FORMAT];
        let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&fmts);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vi)
            .input_assembly_state(&ia)
            .viewport_state(&vp)
            .rasterization_state(&rs)
            .multisample_state(&ms)
            .color_blend_state(&cb)
            .dynamic_state(&dy)
            .layout(prog.pipe_layout)
            .push_next(&mut rendering);
        let p = unsafe { d.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) }.map_err(|(_, e)| vkerr(e))?;
        Ok(p[0])
    }

    /// The texture a shader sampler reads when the material names `name` for it (`None`: nothing usable by that name).
    fn resolve_source(
        &mut self,
        store: &mut TextureStore,
        caches: &mut Caches<'c>,
        image_id: i32,
        effect: Option<usize>,
        name: &str,
    ) -> Option<Src<'c>> {
        if name.is_empty() {
            return None;
        }
        if name == "$mediaThumbnail" || name == "$mediaPreviousThumbnail" {
            self.wants_media = true;
            return Some(Src::Media((name == "$mediaPreviousThumbnail") as usize));
        }
        if name.starts_with("_rt_") || name.starts_with("_alias_") {
            return self.find_fbo(image_id, effect, name).map(Src::Fbo);
        }
        if let Some(fbo) = self.find_fbo(image_id, effect, name) {
            return Some(Src::Fbo(fbo));
        }
        self.file_texture(store, &mut caches.textures, name).map(Src::File)
    }

    /// What every sampler of `prog` reads in pass `p` of image `ip`.
    fn pass_sources(
        &mut self,
        store: &mut TextureStore,
        caches: &mut Caches<'c>,
        ip: &plan::ImagePlan,
        p: &plan::PassPlan,
        prog: &ProgramGpu,
    ) -> Vec<SamplerSource<'c>> {
        let mut sources = vec![];
        for sampler in &prog.samplers {
            let slot = sampler.slot as i32;
            // the first name that resolves to something wins
            let candidates = [
                p.binds.get(&slot).map(|bind| match bind.as_str() {
                    "previous" => p.previous.clone().unwrap_or_else(|| p.input.clone()),
                    other => other.to_string(),
                }),
                p.textures.get(&slot).cloned(),
                (slot == 0).then(|| p.input.clone()),
                sampler.default_texture.clone(),
            ];
            let source = candidates.into_iter().flatten().find_map(|name| self.resolve_source(store, caches, ip.id, p.effect, &name));
            if source.is_none() {
                // a sampler behind a combo (an optional mask) is not read while the combo is off
                let optional = [&prog.program.vertex, &prog.program.fragment]
                    .iter()
                    .any(|stage| stage.samplers.iter().any(|s| s.index == sampler.slot && s.combo.is_some()));
                if optional {
                    log::debug!("pass {} slot {}: optional texture not bound, using white", p.shader, sampler.slot);
                } else {
                    log::warn!("pass {} slot {}: no texture, using white", p.shader, sampler.slot);
                }
            }
            sources.push(SamplerSource { binding: sampler.binding, slot: sampler.slot, source: source.unwrap_or(Src::White) });
        }
        sources
    }

    /// The pipeline for `prog` and these settings; the combinations of a script-toggled image repeat most of their
    /// passes, so each pipeline is built once.
    fn cached_pipeline(&mut self, prog: &Rc<ProgramGpu>, p: &plan::PassPlan) -> Result<vk::Pipeline> {
        let scene_space = p.space == Space::Screen;
        let key = PipelineKey {
            program: Rc::as_ptr(prog) as usize,
            blending: p.blending as u8,
            culling: p.cullmode as u8,
            mask_alpha: p.is_last,
            scene_space,
        };
        if let Some(pipeline) = self.pipeline_cache.get(&key) {
            return Ok(*pipeline);
        }
        let pipeline = self.pipeline(prog, p.blending, p.cullmode, p.is_last, scene_space)?;
        self.pipelines.push(pipeline);
        self.pipeline_cache.insert(key, pipeline);
        Ok(pipeline)
    }

    /// Programs, pipelines and sources for one list of passes of an image (`None`: the image cannot be drawn).
    fn prepare_passes(
        &mut self,
        vfs: &Vfs,
        store: &mut TextureStore,
        caches: &mut Caches<'c>,
        ip: &plan::ImagePlan,
        plan_passes: &[plan::PassPlan],
        tex0_format: Option<u32>,
    ) -> Result<Option<Vec<PreparedPass<'c>>>> {
        let mut passes = vec![];
        for (plan_pass, p) in plan_passes.iter().enumerate() {
            let mut combos = p.combos.clone();
            if let Some(format @ (TEX_FORMAT_RG88 | TEX_FORMAT_R8)) = tex0_format {
                combos.insert("TEX0FORMAT".into(), format as i32);
            }
            // sampler-attached combos (`"combo":"MASK"`) switch on when a texture is bound to
            // that slot (upstream ShaderUnit::parseParameterConfiguration)
            for (slot, c) in we_shader::sampler_combos(&VfsShaders(vfs), &p.shader) {
                if !combos.keys().any(|k| k.eq_ignore_ascii_case(&c)) && p.textures.contains_key(&(slot as i32)) {
                    combos.insert(c, 1);
                }
            }
            let prog = match self.program(vfs, &mut caches.programs, &p.shader, &combos) {
                Ok(prog) => prog,
                Err(e) => {
                    log::warn!("object {} ({}): {e}", ip.id, ip.name);
                    self.stats.images_skipped.push(format!("{} {}: {}", ip.id, ip.name, e.lines().next().unwrap_or("")));
                    return Ok(None);
                }
            };
            let Some(draw_to) = self.find_fbo(ip.id, p.effect, &p.draw_to) else {
                log::warn!("object {}: missing target {}", ip.id, p.draw_to);
                return Ok(None);
            };
            let pipeline = self.cached_pipeline(&prog, p)?;
            let sources = self.pass_sources(store, caches, ip, p, &prog);
            passes.push(PreparedPass { plan_pass, prog, pipeline, draw_to, sources, pass: Rc::new(p.clone()) });
        }
        Ok(Some(passes))
    }

    /// Upload the bind-pose mesh of a puppet image.
    fn puppet_buffers(&self, ip: &plan::ImagePlan, puppet: &puppet::Puppet) -> Result<PuppetBuffers<'c>> {
        let mesh = &puppet.mesh;
        let indices = Buffer::new(
            self.ctx,
            (mesh.indices.len() * 2) as u64,
            vk::BufferUsageFlags::INDEX_BUFFER,
            gpu_allocator::MemoryLocation::CpuToGpu,
            "puppet-indices",
        )?;
        indices.write(0, &mesh.indices.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>());
        Ok(PuppetBuffers {
            positions: Self::vbuf(self.ctx, &mesh.image_space((ip.size.x, ip.size.y)))?,
            texcoords: Self::vbuf(self.ctx, &mesh.uv_flat())?,
            indices,
            index_count: mesh.indices.len() as u32,
        })
    }

    /// Create the framebuffers, programs and buffers of image `ip` (the `plan_index`-th of the plan). An image that
    /// cannot be drawn is skipped with a warning.
    fn prepare_image(
        &mut self,
        vfs: &Vfs,
        store: &mut TextureStore,
        caches: &mut Caches<'c>,
        plan_index: usize,
        ip: &plan::ImagePlan,
    ) -> Result<()> {
        let scope = format!("i{}", ip.id);
        for f in &ip.fbos {
            self.new_fbo(fbo_key(&scope, &f.name), &f.name, f.width, f.height, f.flags)?;
        }
        for (effect_index, f) in &ip.effect_fbos {
            self.new_fbo(fbo_key(&format!("e{}.{}", ip.id, effect_index), &f.name), &f.name, f.width, f.height, f.flags)?;
        }
        // base-texture format drives TEX0FORMAT for all passes
        let tex0_format = ip.base_texture.as_ref().and_then(|n| store.info(n)).map(|t| t.format_id);
        let Some(passes) = self.prepare_passes(vfs, store, caches, ip, &ip.passes, tex0_format)? else {
            return Ok(());
        };
        let mut variants = vec![];
        for (effect_mask, plan_passes) in &ip.variants {
            match self.prepare_passes(vfs, store, caches, ip, plan_passes, tex0_format)? {
                Some(passes) => variants.push(PassVariant { effect_mask: *effect_mask, passes }),
                None => log::warn!("object {}: effect combination {effect_mask:#b} cannot be drawn, it stays as is", ip.id),
            }
        }
        let puppet = ip.puppet.as_ref().map(|p| self.puppet_buffers(ip, p)).transpose()?;
        let geometry = &ip.geometry;
        self.images.push(PreparedImage {
            puppet,
            mvp_screen: None,
            base_pos: geometry.scene_pos,
            base_mvp: None,
            hidden: ip.hidden_initially,
            alpha: None,
            color: None,
            plan: plan_index,
            passes,
            variants,
            effect_mask: ip.default_hidden,
            copy_pos: Self::vbuf(self.ctx, &geometry.copy_pos.concat())?,
            copy_uv: Self::vbuf(self.ctx, &geometry.copy_uv.concat())?,
            scene_pos: Self::vbuf(self.ctx, &geometry.scene_pos.concat())?,
        });
        self.stats.images_rendered += 1;
        Ok(())
    }

    /// Build everything the scene draws with. Returns the texture a video wallpaper's frames go to, if the scene has
    /// one.
    fn prepare(&mut self, vfs: &Vfs, store: &mut TextureStore) -> Result<Option<Rc<GpuImage<'c>>>> {
        let mut caches = Caches::default();
        let plan = self.plan.clone();
        self.stats.images_total = plan.images.len();
        for (plan_index, ip) in plan.images.iter().enumerate() {
            self.prepare_image(vfs, store, &mut caches, plan_index, ip)?;
        }
        self.prepare_particles(vfs, store, &mut caches)?;
        self.drawn = self.drawn_in_order();
        // keep textures/programs alive for the renderer's lifetime
        for (text, image) in self.texts.iter_mut() {
            *image = caches.textures.get(&text.texture).cloned().flatten();
        }
        let video_texture = caches.textures.get(video::TEXTURE).cloned().flatten();
        self.file_textures = caches.textures.into_values().flatten().collect();
        self.programs = caches.programs.into_values().filter_map(|p| p.ok()).collect();
        Ok(video_texture)
    }

    /// The plan's draw order, as indices into `images` and `particles`, without what could not be prepared.
    fn drawn_in_order(&self) -> Vec<Item> {
        let image_of: HashMap<usize, usize> = self.images.iter().enumerate().map(|(i, im)| (im.plan, i)).collect();
        let particle_of: HashMap<usize, usize> = self.particles.iter().enumerate().map(|(i, p)| (p.plan, i)).collect();
        self.plan
            .order
            .iter()
            .filter_map(|item| match item {
                Item::Image(plan_index) => image_of.get(plan_index).map(|&i| Item::Image(i)),
                Item::Particle(plan_index) => particle_of.get(plan_index).map(|&i| Item::Particle(i)),
            })
            .collect()
    }

    fn src_image<'a>(&'a self, s: &'a Src<'c>) -> &'a GpuImage<'c> {
        match s {
            Src::File(i) => i,
            Src::Fbo(i) => &self.fbos[*i],
            Src::White => &self.white,
            Src::Media(i) => self.media_tex[*i].as_deref().unwrap_or(&self.white),
        }
    }

    /// Re-rasterise script-driven text and upload the newest video frame.
    fn update_dynamic_textures(&mut self, time: f32) {
        for (text, image) in self.texts.iter_mut() {
            if text.poll(time).is_none() {
                continue;
            }
            if let Some(image) = image {
                if let Err(e) = update_texture(self.ctx, image, &text.bitmap().mips[0].2) {
                    log::warn!("text {}: {e}", text.id);
                }
            }
        }
        if let Some(video) = &self.video {
            if let Err(e) = video.upload_new_frame(self.ctx) {
                log::warn!("video frame: {e}");
            }
        }
    }

    /// Advance everything that moves independently of drawing: audio, media, scripts, puppets, parallax.
    fn update_dynamics(&mut self, time: f32) {
        let start = std::time::Instant::now();
        self.update_audio(time);
        self.update_media();
        self.run_scripts(time);
        let scripts = start.elapsed();
        self.update_puppets(time);
        self.parallax.update(time);
        if self.timing {
            log::info!(
                "dynamics: scripts {:.3} ms, puppets {:.3} ms",
                scripts.as_secs_f64() * 1e3,
                (start.elapsed() - scripts).as_secs_f64() * 1e3
            );
        }
    }

    /// Start the frame's command buffer and clear the scene buffer to the scene's clear colour.
    fn begin_frame_commands(&self, cb: vk::CommandBuffer) -> Result<()> {
        let d = &self.ctx.device;
        unsafe { d.reset_command_buffer(cb, vk::CommandBufferResetFlags::empty()) }.map_err(vkerr)?;
        unsafe { d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)) }
            .map_err(vkerr)?;
        if let Some(queries) = self.ts_pool {
            unsafe { d.cmd_reset_query_pool(cb, queries, 0, TIMESTAMP_QUERIES) };
        }
        let scene = &self.fbos[self.scene_fbo];
        transition(d, cb, scene, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let [r, g, b] = self.plan.clear;
        unsafe {
            d.cmd_clear_color_image(
                cb,
                scene.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue { float32: [r, g, b, 1.0] },
                &[color_range(1)],
            )
        };
        Ok(())
    }

    /// Run `record`, between two GPU timestamps when `WE_DEBUG_GPU` is set; `name` then describes the span.
    fn timed(
        &mut self,
        cb: vk::CommandBuffer,
        spans: &mut Vec<String>,
        name: impl FnOnce(&Self) -> String,
        record: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let Some(queries) = self.ts_pool else { return record(self) };
        let d = &self.ctx.device;
        let first_query = spans.len() as u32 * 2;
        unsafe { d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, queries, first_query) };
        record(self)?;
        let d = &self.ctx.device;
        unsafe { d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, queries, first_query + 1) };
        spans.push(name(self));
        Ok(())
    }

    /// Record every image pass and particle system in draw order.
    fn record_scene(&mut self, cb: vk::CommandBuffer, time: f32) -> Result<RecordedScene> {
        let mut recorded = RecordedScene::default();
        for n in 0..self.drawn.len() {
            let started = std::time::Instant::now();
            match self.drawn[n] {
                Item::Image(image_index) => {
                    let passes = self.images[image_index].passes.len().min(self.debug_max_pass.unwrap_or(usize::MAX));
                    for pass_index in 0..passes {
                        let name = |r: &Self| {
                            let image = &r.plan.images[r.images[image_index].plan];
                            let pass = &r.images[image_index].passes[pass_index].pass;
                            format!("img {} '{}' pass {} {} -> {}", image.id, image.name, pass_index, pass.shader, pass.draw_to)
                        };
                        self.timed(cb, &mut recorded.gpu_spans, name, |r| r.record_pass(cb, image_index, pass_index, time))?;
                    }
                    recorded.image_time += started.elapsed();
                }
                Item::Particle(particle_index) => {
                    let name = |r: &Self| format!("particle {}", r.plan.particles[r.particles[particle_index].plan].name);
                    self.timed(cb, &mut recorded.gpu_spans, name, |r| r.record_particle(cb, particle_index, time))?;
                    recorded.particle_time += started.elapsed();
                }
            }
        }
        Ok(recorded)
    }

    /// Print the slowest GPU spans of the frame (`WE_DEBUG_GPU`).
    fn print_gpu_times(&self, queries: vk::QueryPool, spans: &[String]) {
        const SHOWN: usize = 25;
        let ctx = self.ctx;
        let mut ticks = vec![0u64; spans.len() * 2];
        if spans.is_empty()
            || unsafe {
                ctx.device.get_query_pool_results(queries, 0, &mut ticks, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT)
            }
            .is_err()
        {
            return;
        }
        let nanoseconds_per_tick = unsafe { ctx.instance.get_physical_device_properties(ctx.physical) }.limits.timestamp_period as f64;
        let mut rows: Vec<(f64, &String)> = spans
            .iter()
            .enumerate()
            .map(|(i, name)| (ticks[i * 2 + 1].saturating_sub(ticks[i * 2]) as f64 * nanoseconds_per_tick / 1e6, name))
            .collect();
        let total: f64 = rows.iter().map(|r| r.0).sum();
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        eprintln!("GPU total {:.2} ms; top:", total);
        for (ms, name) in rows.iter().take(SHOWN) {
            eprintln!("  {:6.3} ms  {}", ms, name);
        }
    }

    /// Render one frame of the scene into the scene framebuffer.
    pub fn render_frame(&mut self, time: f32) -> Result<()> {
        let t_start = std::time::Instant::now();
        self.update_dynamic_textures(time);
        let ctx = self.ctx;
        let d = &ctx.device;
        let t_reset = std::time::Instant::now();
        for pool in &self.pools {
            unsafe { d.reset_descriptor_pool(*pool, vk::DescriptorPoolResetFlags::empty()) }.map_err(vkerr)?;
        }
        self.pool_at = 0;
        let t_reset = t_reset.elapsed();
        self.ubo_off = 0;
        let cb = self.frame_cb;
        self.begin_frame_commands(cb)?;
        self.update_dynamics(time);
        let t_pre = t_start.elapsed();
        let recorded = self.record_scene(cb, time)?;
        // leave the scene buffer ready for blit
        transition(d, cb, &self.fbos[self.scene_fbo], vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        unsafe { d.end_command_buffer(cb) }.map_err(vkerr)?;
        let fence = self.frame_fence;
        unsafe { d.reset_fences(&[fence]) }.map_err(vkerr)?;
        let cbs = [cb];
        let t_rec = t_start.elapsed();
        let submitted = unsafe {
            d.queue_submit(ctx.queue, &[vk::SubmitInfo::default().command_buffers(&cbs)], fence)
                .and_then(|_| d.wait_for_fences(&[fence], true, u64::MAX))
        };
        if let (Some(queries), true) = (self.ts_pool, submitted.is_ok()) {
            self.print_gpu_times(queries, &recorded.gpu_spans);
        }
        if self.timing {
            log::info!(
                "frame: record {:.2} ms, submit+wait {:.2} ms (pre {:.2}, images {:.2}, particles {:.2}, pool reset {:.3})",
                t_rec.as_secs_f64() * 1e3,
                (t_start.elapsed() - t_rec).as_secs_f64() * 1e3,
                t_pre.as_secs_f64() * 1e3,
                recorded.image_time.as_secs_f64() * 1e3,
                recorded.particle_time.as_secs_f64() * 1e3,
                t_reset.as_secs_f64() * 1e3
            );
        }
        submitted.map_err(vkerr)
    }

    /// Follow the playing media while a script or a pass wants it: new covers become textures, changes go to scripts.
    fn update_media(&mut self) {
        if !(self.wants_media || self.script.as_ref().is_some_and(|s| s.wants_media)) {
            return;
        }
        if self.media_watch.is_none() {
            self.media_watch = self.media.as_ref().map(|m| m.watch());
        }
        let Some(up) = self.media_watch.as_mut().and_then(|w| w.poll()) else { return };
        let thumbnail = up.cover.is_some();
        if let Some(cover) = up.cover {
            let prev = self.media_tex[0].take();
            self.media_tex[0] = cover.and_then(|c| {
                let dec = textures::Decoded::rgba8(c.width, c.height, c.rgba.clone());
                match upload_texture(self.ctx, &mut self.samplers, &dec, "$mediaThumbnail") {
                    Ok(i) => Some(Rc::new(i)),
                    Err(e) => {
                        log::warn!("media cover: {e}");
                        None
                    }
                }
            });
            // the very first cover has no predecessor: the cross-fade then shows the same image
            self.media_tex[1] = prev.or_else(|| self.media_tex[0].clone());
        }
        let i = up.info;
        self.media_event = Some(we_script::MediaEvent {
            metadata: up.metadata,
            thumbnail,
            has_thumbnail: self.media_tex[0].is_some(),
            title: i.title,
            artist: i.artist,
            album: i.album,
            state: i.state as u8,
            position: i.position,
            duration: i.duration,
        });
    }

    fn alloc_ubo(&mut self, data: &[u8]) -> (u64, u64) {
        let off = (self.ubo_off + 255) & !255;
        self.ubo.write(off, data);
        self.ubo_off = off + data.len();
        (off as u64, data.len() as u64)
    }

    /// Follow the system output while a shader or script reads it (the capture stream is only open then).
    fn update_audio(&mut self, time: f32) {
        let dt = (time - self.last_audio).max(0.0);
        self.last_audio = time;
        if !(self.wants_audio || self.script.as_ref().is_some_and(|s| s.wants_audio())) {
            return;
        }
        if self.spectrum.is_none() {
            self.spectrum = self.audio.as_ref().and_then(|a| a.spectrum());
        }
        if let Some(spectrum) = &mut self.spectrum {
            let bands = *spectrum.bands(dt);
            // once a second
            if self.debug_audio && time.floor() != (time - dt).floor() {
                let peak = |channel: &[f32]| channel.iter().cloned().fold(0.0f32, f32::max);
                eprintln!("audio spectrum peak: left {:.2} right {:.2}", peak(&bands.left), peak(&bands.right));
            }
            self.bands = Some(bands);
        }
    }

    /// The descriptor set of a draw with `prog`: uniform buffers filled from `constants` and `frame`, and `sources`
    /// bound to the samplers.
    fn make_set(
        &mut self,
        prog: &ProgramGpu,
        constants: &BTreeMap<String, we_scene::Setting>,
        frame: &Frame,
        sources: &[SamplerSource<'c>],
    ) -> Result<vk::DescriptorSet> {
        self.wants_audio |= prog.audio;
        let d = &self.ctx.device;
        let layouts = [prog.set_layout];
        let set = loop {
            let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pools[self.pool_at]).set_layouts(&layouts);
            match unsafe { d.allocate_descriptor_sets(&info) } {
                Ok(v) => break v[0],
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => {
                    self.pool_at += 1;
                    if self.pool_at == self.pools.len() {
                        self.pools.push(new_descriptor_pool(d)?);
                    }
                }
                Err(e) => return Err(vkerr(e)),
            }
        };
        let mut buffer_infos: Vec<(u32, [vk::DescriptorBufferInfo; 1])> = vec![];
        for (binding, stage) in [(VERTEX_UBO_BINDING, &prog.program.vertex), (FRAGMENT_UBO_BINDING, &prog.program.fragment)] {
            if stage.ubo_size == 0 {
                continue;
            }
            let mut buf = vec![0u8; stage.ubo_size as usize];
            for uniform in &stage.uniforms {
                if let Some(v) = uniforms::value_for(uniform, constants, frame) {
                    write_uniform(&mut buf, uniform, &v);
                }
            }
            let (offset, range) = self.alloc_ubo(&buf);
            buffer_infos.push((binding, [vk::DescriptorBufferInfo { buffer: self.ubo.buffer, offset, range }]));
        }
        let image_infos: Vec<[vk::DescriptorImageInfo; 1]> = sources
            .iter()
            .map(|s| {
                let image = self.src_image(&s.source);
                [vk::DescriptorImageInfo {
                    sampler: image.sampler,
                    image_view: image.view,
                    image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                }]
            })
            .collect();
        let mut writes = vec![];
        for (binding, info) in &buffer_infos {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(*binding)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(info),
            );
        }
        for (source, info) in sources.iter().zip(&image_infos) {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(source.binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(info),
            );
        }
        unsafe { d.update_descriptor_sets(&writes, &[]) };
        Ok(set)
    }

    /// `g_TextureNResolution` of every sampler of a draw, by slot.
    fn texture_resolutions(&self, sources: &[SamplerSource<'c>]) -> HashMap<u32, [f32; 4]> {
        sources.iter().map(|s| (s.slot, self.src_image(&s.source).resolution)).collect()
    }

    /// Copy the scene buffer into the snapshot buffer: what a pass that samples the scene while drawing into it reads.
    fn copy_scene_to_snapshot(&self, cb: vk::CommandBuffer) {
        let d = &self.ctx.device;
        let (src, dst) = (&self.fbos[self.scene_fbo], &self.fbos[self.snapshot]);
        transition(d, cb, src, vk::ImageLayout::TRANSFER_SRC_OPTIMAL);
        transition(d, cb, dst, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
        let region = vk::ImageCopy::default().src_subresource(color_layers(0)).dst_subresource(color_layers(0)).extent(vk::Extent3D {
            width: src.width,
            height: src.height,
            depth: 1,
        });
        unsafe {
            d.cmd_copy_image(
                cb,
                src.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dst.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            )
        };
    }

    /// The shader constants of an effect pass that scripts drive: keyframe animations they started and values they
    /// return replace the authored ones.
    fn driven_constants(&self, image: &plan::ImagePlan, pass: &plan::PassPlan, time: f32) -> Vec<(String, we_scene::Value)> {
        let Some(effect_id) = pass.effect.and_then(|effect| image.effect_ids.get(effect)) else { return vec![] };
        if self.anims.is_empty() && self.script_constants.is_empty() {
            return vec![];
        }
        pass.constants
            .iter()
            .filter_map(|(name, constant)| {
                let key = (*effect_id, name.clone());
                if let Some(value) = self.script_constants.get(&key) {
                    return Some((name.clone(), scripting::scripted_value(&constant.value, value)?));
                }
                let (animation, player) = (constant.animation.as_ref()?, self.anims.get(&key)?);
                Some((name.clone(), we_scene::Value::Float(animation.at(player.elapsed(time)))))
            })
            .collect()
    }

    /// The built-in uniforms of one pass of an image.
    fn image_frame(
        &self,
        prepared: &PreparedImage<'c>,
        image: &plan::ImagePlan,
        pass: &plan::PassPlan,
        tex_res: HashMap<u32, [f32; 4]>,
        time: f32,
    ) -> Frame {
        let mvp = match pass.space {
            Space::Copy => image.mvp_copy,
            Space::Pass => Mat4::IDENTITY,
            Space::Screen => {
                let mvp = prepared.mvp_screen.unwrap_or(image.mvp_screen);
                // an image a script moved is left unchecked: its rectangle is no longer the planned one
                let parallax = if prepared.mvp_screen.is_some() {
                    self.parallax.offset(image.parallax_depth)
                } else {
                    self.parallax.offset_within_scene(image.parallax_depth, &mvp, &image.geometry.scene_pos)
                };
                mvp * Mat4::from_translation(parallax)
            }
        };
        Frame {
            audio: self.bands,
            time,
            ambient: self.plan.ambient,
            skylight: self.plan.skylight,
            brightness: image.brightness,
            alpha: prepared.alpha.unwrap_or(image.alpha),
            color: prepared.color.unwrap_or(image.color),
            mvp,
            model: opengl::orthographic(0.0, image.size.x, 0.0, image.size.y, -1.0, 1.0),
            scene_size: Vec2::new(self.plan.width as f32, self.plan.height as f32),
            tex_res,
            extra: vec![],
        }
    }

    /// Record pass `pass_index` of the prepared image `image_index`.
    fn record_pass(&mut self, cb: vk::CommandBuffer, image_index: usize, pass_index: usize, time: f32) -> Result<()> {
        let d = &self.ctx.device;
        let plan = self.plan.clone();
        let prepared_pass = &self.images[image_index].passes[pass_index];
        let pass = prepared_pass.pass.clone();
        if pass.space == Space::Screen && self.images[image_index].hidden {
            return Ok(());
        }
        let image_plan = &plan.images[self.images[image_index].plan];
        let (target, prog, pipeline, mut sources) =
            (prepared_pass.draw_to, prepared_pass.prog.clone(), prepared_pass.pipeline, prepared_pass.sources.clone());
        let plan_pass = prepared_pass.plan_pass;

        // feedback: a pass that samples the scene buffer while writing to it reads a snapshot
        let scene_id = self.scene_fbo;
        let mut needs_snapshot = false;
        if target == scene_id {
            for sampler in sources.iter_mut().filter(|s| matches!(s.source, Src::Fbo(f) if f == scene_id)) {
                sampler.source = Src::Fbo(self.snapshot);
                needs_snapshot = true;
            }
        }
        if needs_snapshot {
            self.copy_scene_to_snapshot(cb);
        }
        for sampler in &sources {
            transition(d, cb, self.src_image(&sampler.source), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        }
        transition(d, cb, &self.fbos[target], vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);

        let frame = self.image_frame(&self.images[image_index], image_plan, &pass, self.texture_resolutions(&sources), time);
        let driven = self.driven_constants(image_plan, &pass, time);
        let set = if driven.is_empty() {
            self.make_set(&prog, &pass.constants, &frame, &sources)?
        } else {
            let mut constants = pass.constants.clone();
            for (name, value) in driven {
                if let Some(constant) = constants.get_mut(&name) {
                    constant.value = value;
                }
            }
            self.make_set(&prog, &constants, &frame, &sources)?
        };

        let target_image = &self.fbos[target];
        let prepared = &self.images[image_index];
        // a puppet mesh does not cover its target, so the copy pass starts from transparent
        let mesh = if pass.space == Space::Copy { prepared.puppet.as_ref() } else { None };
        let load_op = if mesh.is_some() { vk::AttachmentLoadOp::CLEAR } else { vk::AttachmentLoadOp::LOAD };
        let (positions, texcoords) = match pass.space {
            Space::Copy => (&prepared.copy_pos, &prepared.copy_uv),
            Space::Pass => (&self.pass_pos, &self.pass_uv),
            // an image without effects draws its (padded) base texture straight to the scene:
            // sample only the used part of the power-of-two canvas
            Space::Screen if plan_pass == 0 => (&prepared.scene_pos, &prepared.copy_uv),
            Space::Screen => (&prepared.scene_pos, &self.pass_uv),
        };
        let wants_vertex_color = prog.program.vertex.attributes.iter().any(|a| a.name == "a_Color");
        begin_draw(d, cb, target_image.view, (target_image.width, target_image.height), load_op, pipeline);
        unsafe {
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::GRAPHICS, prog.pipe_layout, 0, &[set], &[]);
            if let Some(mesh) = mesh {
                d.cmd_bind_vertex_buffers(cb, 0, &[mesh.positions.buffer, mesh.texcoords.buffer], &[0, 0]);
            } else {
                d.cmd_bind_vertex_buffers(cb, 0, &[positions.buffer, texcoords.buffer], &[0, 0]);
            }
            if wants_vertex_color {
                d.cmd_bind_vertex_buffers(cb, 2, &[self.ones.buffer], &[0]);
            }
            if let Some(mesh) = mesh {
                d.cmd_bind_index_buffer(cb, mesh.indices.buffer, 0, vk::IndexType::UINT16);
                d.cmd_draw_indexed(cb, mesh.index_count, 1, 0, 0, 0);
            } else {
                d.cmd_draw(cb, 6, 1, 0, 0);
            }
            d.cmd_end_rendering(cb);
        }
        self.stats.passes += 1;
        Ok(())
    }

    /// Render a frame and return it as top-down RGBA8 at the requested size, mapping the scene
    /// onto the output with the given scaling mode (clamp-to-edge outside the scene, as upstream).
    pub fn screenshot(&mut self, time: f32, width: u32, height: u32, scaling: Scaling) -> Result<image::RgbaImage> {
        self.screenshot_region(time, width, height, scaling, None)
    }

    /// Like [`Self::screenshot`] for one output of a spanned wallpaper: the `width`x`height` part at `offset` of a
    /// `canvas`, to which the scene is scaled as a whole (`span` = `(canvas, offset)`).
    pub fn screenshot_region(
        &mut self,
        time: f32,
        width: u32,
        height: u32,
        scaling: Scaling,
        span: Option<((u32, u32), (u32, u32))>,
    ) -> Result<image::RgbaImage> {
        self.render_frame(time)?;
        let pr = self.presenter_region(width, height, scaling, span)?;
        pr.out.submit_once(|_, cb| pr.record(self, cb)).map_err(vkerr)?;
        let mut rgba = pr.out.read_rgba(vk::ImageLayout::TRANSFER_SRC_OPTIMAL).map_err(vkerr)?;
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| "bad readback".to_string())
    }

    /// (frames decoded, frames replaced before they were shown) of a video wallpaper.
    pub fn video_stats(&self) -> Option<(u64, u64)> {
        self.video.as_ref().map(|v| v.player.counters())
    }

    pub fn properties(&self) -> &Properties {
        &self.props
    }
}

impl Drop for Renderer<'_> {
    fn drop(&mut self) {
        let d = &self.ctx.device;
        unsafe {
            let _ = d.device_wait_idle();
            for p in self.pipelines.drain(..) {
                d.destroy_pipeline(p, None);
            }
            for p in self.programs.drain(..) {
                d.destroy_pipeline_layout(p.pipe_layout, None);
                d.destroy_descriptor_set_layout(p.set_layout, None);
                d.destroy_shader_module(p.vs, None);
                d.destroy_shader_module(p.fs, None);
            }
            for p in self.pools.drain(..) {
                d.destroy_descriptor_pool(p, None);
            }
            d.destroy_fence(self.frame_fence, None);
            d.destroy_command_pool(self.cmd_pool, None);
        }
        self.particles.clear();
        self.images.clear();
        self.file_textures.clear();
        self.fbos.clear();
        self.samplers.destroy(self.ctx);
    }
}

/// A descriptor pool for one frame's sets. Sized for a typical scene (a set holds 2 uniform buffers and a handful of
/// samplers); the renderer adds another when a pool runs out.
fn new_descriptor_pool(d: &ash::Device) -> Result<vk::DescriptorPool> {
    const SETS: u32 = 256;
    let sizes = [
        vk::DescriptorPoolSize { ty: vk::DescriptorType::UNIFORM_BUFFER, descriptor_count: SETS * 2 },
        vk::DescriptorPoolSize { ty: vk::DescriptorType::COMBINED_IMAGE_SAMPLER, descriptor_count: SETS * 8 },
    ];
    unsafe { d.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(SETS).pool_sizes(&sizes), None) }.map_err(vkerr)
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn halves_of_a_spanned_canvas_meet_in_the_middle() {
        // the whole canvas shows the scene stretched: left half u 0..0.5, right half u 0.5..1
        let whole = present_uvs(Scaling::Stretch, 4000.0, 1000.0, 1920.0, 1080.0);
        assert_eq!(whole, [0.0, 1.0, 0.0, 1.0]);
        let left = region_uvs(whole, (4000, 1000), (0, 0), (2000, 1000));
        let right = region_uvs(whole, (4000, 1000), (2000, 0), (2000, 1000));
        assert_eq!(left, [0.0, 0.5, 0.0, 1.0]);
        assert_eq!(right, [0.5, 1.0, 0.0, 1.0]);
    }

    #[test]
    fn an_output_shorter_than_the_canvas_shows_a_band() {
        let r = region_uvs([0.0, 1.0, 0.0, 1.0], (4000, 1440), (2560, 120), (1440, 1200));
        assert!((r[2] - 120.0 / 1440.0).abs() < 1e-6 && (r[3] - 1320.0 / 1440.0).abs() < 1e-6, "{r:?}");
        assert!((r[0] - 0.64).abs() < 1e-6 && (r[1] - 1.0).abs() < 1e-6, "{r:?}");
    }

    #[test]
    fn default_scaling_crops_a_wide_scene_instead_of_leaving_bars() {
        let inside = |uv: [f32; 4]| uv.iter().all(|x| (-1e-4..=1.0 + 1e-4).contains(x));
        // a 5760x1080 scene on a 16:9 output: upstream's fit would leave bands above and below
        let wide = present_uvs(Scaling::Default, 2560.0, 1440.0, 5760.0, 1080.0);
        assert!(inside(wide), "{wide:?}");
        assert_eq!(wide, present_uvs(Scaling::Fill, 2560.0, 1440.0, 5760.0, 1080.0));
        // the whole height is shown and the middle of the scene is kept
        assert!((wide[3] - wide[2]).abs() > 0.999 && ((wide[0] + wide[1]) / 2.0 - 0.5).abs() < 1e-3, "{wide:?}");
        // a scene of the output's own shape, or a slightly narrower one, is untouched
        assert_eq!(present_uvs(Scaling::Default, 1920.0, 1080.0, 1920.0, 1080.0), [0.0, 1.0, 0.0, 1.0]);
        assert!(inside(present_uvs(Scaling::Default, 2560.0, 1440.0, 1920.0, 1080.0)));
        // a tall scene on a wide output keeps upstream's fit (bars at the sides, nothing cropped)
        let tall = present_uvs(Scaling::Default, 1920.0, 1080.0, 1080.0, 1920.0);
        assert!(tall[0] < 0.0 && tall[1] > 1.0, "{tall:?}");
    }

    #[test]
    fn fit_letterboxing_is_decided_over_the_whole_canvas() {
        // a 16:9 scene fitted into a very wide canvas leaves bars at both ends of the canvas, not of each output
        let uv = present_uvs(Scaling::Fit, 4000.0, 1000.0, 1920.0, 1080.0);
        assert!(uv[0] < 0.0 && uv[1] > 1.0, "{uv:?}");
        let left = region_uvs(uv, (4000, 1000), (0, 0), (2000, 1000));
        let right = region_uvs(uv, (4000, 1000), (2000, 0), (2000, 1000));
        assert!((left[1] - right[0]).abs() < 1e-6, "the halves must join");
        assert!(left[0] < 0.0 && right[1] > 1.0);
    }
}
