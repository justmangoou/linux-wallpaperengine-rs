//! On-screen display of one or more wallpapers (window or layer surfaces), shared by `run` and the
//! upstream-style command line.

use crate::props;
use anyhow::{Context, Result};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};
use we_render::{Clamp, Scaling};

#[derive(Default)]
pub struct ShowTarget {
    /// Output connector (layer mode); `None`: compositor's choice / the window.
    pub output: Option<String>,
    /// Workshop id or path (ignored when there is a playlist).
    pub bg: String,
    pub scaling: Scaling,
    pub clamp: Clamp,
    /// Rotated through instead of `bg`.
    pub playlist: Option<crate::playlist::Definition>,
    /// Targets of one group show a single wallpaper spanned across their outputs (`--screen-span`).
    pub group: Option<usize>,
}

/// What the outputs of a spanned group share: one renderer, one scene clock.
struct Shared<'c> {
    renderer: we_render::Renderer<'c>,
    created: Instant,
    last_render: Option<f32>,
}

#[derive(Default)]
pub struct Debug {
    pub base_only: bool,
    pub only_object: Option<i32>,
    pub skip_objects: Vec<i32>,
    pub skip_effects: Vec<i32>,
}

pub struct ShowOpts {
    pub mode: we_output::Mode,
    pub size: (u32, u32),
    pub targets: Vec<ShowTarget>,
    pub fps: f32,
    pub pause: we_output::PausePolicy,
    pub assets: Option<PathBuf>,
    pub props: Vec<(String, String)>,
    pub no_particles: bool,
    pub disable_mouse: bool,
    pub disable_parallax: bool,
    pub validate: bool,
    pub gpu: Option<String>,
    /// 0 = auto
    pub render_scale: f32,
    pub debug: Debug,
    /// Pretend the pointer sits here (output pixels); for testing scripts.
    pub fake_cursor: Option<(f64, f64)>,
    /// Quit after this many seconds (0 = never).
    pub duration: f32,
    /// Save the last frame of the first target here when quitting.
    pub dump_frame: Option<PathBuf>,
    pub audio: we_audio::Options,
    /// ffmpeg `-hwaccel` for video wallpapers (`None`: `auto`).
    pub hwdec: Option<String>,
}

struct Loaded {
    dir: PathBuf,
    vfs: we_scene::Vfs,
    wallpaper: we_scene::Wallpaper,
    /// Where the scripts' `localStorage` is kept: one file per wallpaper.
    storage: Option<PathBuf>,
    /// Sound files read so far (kept so a rebuild hands the mixer the same bytes: sounds then keep playing).
    sounds: RefCell<HashMap<String, we_audio::Data>>,
}

impl Loaded {
    /// A sound file as the mixer wants it: played from the file (nothing held in memory) when it has one.
    fn open_sound(&self, file: &str, what: &str) -> Option<we_audio::Data> {
        if let Some((f, offset, len)) = self.vfs.file_range(file) {
            return Some(we_audio::Data::File(we_audio::FileRange::new(f, offset, len)));
        }
        match self.vfs.read(file) {
            Ok(bytes) => Some(we_audio::Data::Memory(bytes.into())),
            Err(e) => {
                log::warn!("{what} {file}: {e}");
                None
            }
        }
    }

    /// The wallpaper's sound objects, with the volumes the properties resolve to now.
    fn sounds(&self, w: &we_scene::Wallpaper) -> Vec<we_audio::Spec> {
        if let we_scene::Content::Video(file) = &w.content {
            // a video's audio track plays like a looping scene sound (the decoder skips the video track); it starts
            // together with the picture and loops with it. Not cached: a rebuild restarts the picture, so the sound
            // has to restart as well.
            let Some(data) = self.open_sound(file, "video sound") else { return vec![] };
            return vec![we_audio::Spec {
                key: format!("video:{file}"),
                object: 0,
                data,
                volume: 1.0,
                mode: we_audio::Mode::Loop,
                silent: false,
            }];
        }
        let we_scene::Content::Scene(scene) = &w.content else { return vec![] };
        let mut out = vec![];
        for o in &scene.objects {
            let we_scene::ObjectKind::Sound(s) = &o.kind else { continue };
            let random = s.playback_mode.as_deref() == Some("random");
            let mode = if random { we_audio::Mode::Random { min: s.min_time, max: s.max_time } } else { we_audio::Mode::Loop };
            let volume = s.volume.resolve(&w.properties).as_f32().clamp(0.0, 1.0);
            for file in &s.sounds {
                let cached = self.sounds.borrow().get(file).cloned();
                let Some(data) = cached.or_else(|| {
                    let d = self.open_sound(file, "sound")?;
                    self.sounds.borrow_mut().insert(file.clone(), d.clone());
                    Some(d)
                }) else {
                    continue;
                };
                out.push(we_audio::Spec { key: format!("{}:{file}", o.id), object: o.id, data, volume, mode, silent: s.start_silent });
            }
        }
        out
    }
}

/// Where compiled shaders are cached (`WE_NO_SHADER_CACHE` turns the cache off). Old entries are pruned on first use.
pub fn shader_cache_dir() -> Option<PathBuf> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if std::env::var_os("WE_NO_SHADER_CACHE").is_some() {
            return None;
        }
        let dir = dirs::cache_dir()?.join("linux-wallpaperengine-rs").join("shaders");
        we_shader::prune_cache(&dir);
        Some(dir)
    })
    .clone()
}

fn storage_file(dir: &Path) -> Option<PathBuf> {
    let name: String =
        dir.file_name()?.to_string_lossy().chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    Some(dirs::data_dir()?.join("linux-wallpaperengine-rs").join("localstorage").join(format!("{name}.json")))
}

/// An output shows its wallpaper while it holds a lease; `generation` tells a newer lease from the one a painter made.
struct SoundLease {
    generation: u64,
    _lease: we_audio::Lease,
}

/// The sound lease of each output: present while the output shows its wallpaper.
type Leases = RefCell<Vec<Option<SoundLease>>>;

/// Gives an output's sound lease back when its painter goes away (unplugged output, rebuild), unless a newer one took over.
struct Release<'a> {
    leases: &'a Leases,
    output: usize,
    generation: u64,
}
impl Drop for Release<'_> {
    fn drop(&mut self) {
        let mut leases = self.leases.borrow_mut();
        if leases[self.output].as_ref().is_some_and(|l| l.generation == self.generation) {
            leases[self.output] = None;
        }
    }
}

/// Where each output starts: its playlist's current item (an item that fails to load is skipped) or its single
/// wallpaper. The outputs of a spanned group show what the first of them shows.
fn first_projects(
    targets: &[ShowTarget],
    rotations: &RefCell<Vec<Option<crate::playlist::Rotation>>>,
    lead_of: &dyn Fn(usize) -> usize,
    load: &dyn Fn(&Path) -> Result<Rc<Loaded>>,
) -> Result<Vec<PathBuf>> {
    let mut first: Vec<PathBuf> = vec![];
    for (ti, target) in targets.iter().enumerate() {
        if lead_of(ti) != ti {
            first.push(first[lead_of(ti)].clone());
            continue;
        }
        loop {
            let dir = match &rotations.borrow()[ti] {
                Some(r) => r.current().to_path_buf(),
                None => we_scene::resolve_project(&target.bg).with_context(|| format!("wallpaper {:?} not found", target.bg))?,
            };
            match load(&dir) {
                Ok(_) => {
                    first.push(dir);
                    break;
                }
                Err(e) => {
                    // a playlist goes on with its next item; a single wallpaper is an error
                    let mut rot = rotations.borrow_mut();
                    let Some(r) = rot[ti].as_mut() else { return Err(e) };
                    log::error!("playlist item {}: {e:#}", dir.display());
                    r.fail_current();
                    if !r.advance() {
                        return Err(e).context("no playlist item could be loaded");
                    }
                }
            }
        }
    }
    Ok(first)
}

/// Loading leaves a lot of freed-but-retained heap behind (decoded textures, shader sources): hand it back.
fn trim_heap() {
    unsafe { libc::malloc_trim(0) };
    if std::env::var_os("WE_DEBUG_MEM").is_some() {
        let m = unsafe { libc::mallinfo2() };
        eprintln!("heap: in use {} MB, free {} MB, mmapped {} MB", m.uordblks >> 20, m.fordblks >> 20, m.hblkhd >> 20);
    }
}

/// Write the presented frame (opaque) to `path`.
fn save_frame(presenter: &we_render::Presenter, path: &Path) -> Result<()> {
    let mut rgba = presenter.out.read_rgba(ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL)?;
    rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|px| px[3] = 255);
    image::RgbaImage::from_raw(presenter.width, presenter.height, rgba).context("bad frame")?.save(path)?;
    Ok(())
}

fn cursor_kind(kind: we_output::PointerKind) -> we_render::CursorKind {
    match kind {
        we_output::PointerKind::Move => we_render::CursorKind::Move,
        we_output::PointerKind::Down => we_render::CursorKind::Down,
        we_output::PointerKind::Up => we_render::CursorKind::Up,
    }
}

/// `WE_DEBUG_VALIDATION`: list what the validation layer reported.
pub fn print_validation_log(ctx: &we_gpu::Context) {
    if std::env::var_os("WE_DEBUG_VALIDATION").is_some() {
        for l in ctx.validation_log() {
            eprintln!("  validation: {l}");
        }
    }
}

/// What building a renderer needs besides the project it shows.
struct RenderEnv<'a, 'c> {
    ctx: &'c we_gpu::Context,
    opts: &'a ShowOpts,
    audio: &'a we_audio::Audio,
    media: &'a we_media::Media,
    sounds_wanted: bool,
}

impl<'c> RenderEnv<'_, 'c> {
    /// A renderer for `project` on an output of `size` pixels (`span`: its share of a spanned canvas), with the sounds
    /// of the wallpaper started under `key`.
    fn build_shared(
        &self,
        project: &Loaded,
        props_file: Option<&Path>,
        key: &str,
        size: (u32, u32),
        span: Option<we_output::Span>,
        target: &ShowTarget,
    ) -> Result<Rc<RefCell<Shared<'c>>>> {
        let o = self.opts;
        let started = Instant::now();
        let merged = props::merged(props_file, &o.props);
        let wallpaper = we_scene::Wallpaper::load_with(&project.vfs, &project.dir, &merged)?;
        let render_options = we_render::RenderOptions {
            overrides: merged,
            output_size: span.map_or(size, |s| s.canvas),
            base_only: o.debug.base_only,
            only_object: o.debug.only_object,
            skip_objects: o.debug.skip_objects.clone(),
            skip_effects: o.debug.skip_effects.clone(),
            no_particles: o.no_particles,
            render_scale: o.render_scale,
            disable_parallax: o.disable_parallax,
            storage: project.storage.clone(),
            audio: Some(self.audio.clone()),
            audio_key: key.to_string(),
            media: Some(self.media.clone()),
            shader_cache: shader_cache_dir(),
            project_dir: Some(project.dir.clone()),
            hwdec: o.hwdec.clone(),
        };
        let mut renderer = we_render::Renderer::new(self.ctx, &project.vfs, &wallpaper, &render_options).map_err(anyhow::Error::msg)?;
        renderer.set_present_clamp(target.clamp);
        if let Some(sp) = span {
            renderer.set_output(sp.canvas.0, sp.canvas.1, target.scaling);
        }
        // sounds start once the renderer is up (loading can take seconds, and scripts may silence a sound at its first
        // frame): replace this wallpaper's set (matching ones keep playing)
        if self.sounds_wanted {
            self.audio.set_sounds(key, project.sounds(&wallpaper));
        }
        trim_heap();
        log::info!("renderer built in {} ms", started.elapsed().as_millis());
        Ok(Rc::new(RefCell::new(Shared { renderer, created: Instant::now(), last_render: None })))
    }
}

pub fn show(o: ShowOpts) -> Result<()> {
    let assets = o.assets.clone().or_else(we_scene::default_assets_dir);
    // one audio engine for the process; its threads start only when a wallpaper has sounds or audio-reactive parts
    let audio = we_audio::Audio::new(o.audio);
    // each distinct background is parsed once, however many outputs show it; one that no output shows any more is dropped
    let loaded: RefCell<HashMap<PathBuf, Rc<Loaded>>> = Default::default();
    let load = |dir: &Path| -> Result<Rc<Loaded>> {
        if let Some(l) = loaded.borrow().get(dir) {
            return Ok(l.clone());
        }
        let vfs = we_scene::Vfs::for_project(dir, assets.as_deref())?;
        let merged = props::merged(props::file_for(dir).as_deref(), &o.props);
        let wallpaper = we_scene::Wallpaper::load_with(&vfs, dir, &merged)?;
        let l = Rc::new(Loaded { dir: dir.to_path_buf(), vfs, wallpaper, storage: storage_file(dir), sounds: Default::default() });
        loaded.borrow_mut().insert(dir.to_path_buf(), l.clone());
        Ok(l)
    };
    // the first target of a spanned group leads it: the others show what it shows
    let lead_of =
        |ti: usize| -> usize { o.targets[ti].group.and_then(|g| o.targets.iter().position(|t| t.group == Some(g))).unwrap_or(ti) };
    // playlists: where each output is in its list; `dirs` is the project each output shows now
    let rotations: RefCell<Vec<Option<crate::playlist::Rotation>>> = RefCell::new(
        o.targets
            .iter()
            .enumerate()
            .map(|(ti, t)| if lead_of(ti) == ti { t.playlist.clone().map(crate::playlist::Rotation::new) } else { None })
            .collect(),
    );
    let first = first_projects(&o.targets, &rotations, &lead_of, &load)?;
    let dirs = RefCell::new(first);
    let title = load(&dirs.borrow()[0])?.wallpaper.title.clone();
    // a playlist output whose time is up shows its next item: true when the project changed
    let switch = |ti: usize| -> bool {
        let old = dirs.borrow()[ti].clone();
        loop {
            let mut rot = rotations.borrow_mut();
            let Some(r) = rot[ti].as_mut() else { return false };
            if !r.advance() {
                return false;
            }
            let next = r.current().to_path_buf();
            match load(&next) {
                Ok(_) => {
                    drop(rot);
                    let mut d = dirs.borrow_mut();
                    for j in 0..d.len() {
                        if lead_of(j) == ti {
                            d[j] = next.clone();
                        }
                    }
                    break;
                }
                Err(e) => {
                    log::error!("playlist item {}: {e:#}", next.display());
                    r.fail_current();
                }
            }
        }
        // the old project's sounds go with it, and its parsed data once no output shows it
        let still_used = dirs.borrow().contains(&old);
        if !still_used {
            loaded.borrow_mut().remove(&old);
            audio.set_sounds(&old.to_string_lossy(), vec![]);
        }
        true
    };
    let switch_ref = &switch;
    let ctx = we_gpu::Context::new(&we_gpu::ContextOptions {
        validation: o.validate,
        device_hint: o.gpu.clone(),
        present: true,
        restrict_drivers: true,
    })?;
    let cfg = we_output::Config {
        mode: match &o.mode {
            we_output::Mode::Window { .. } => we_output::Mode::Window { title: format!("linux-wallpaperengine-rs: {title}") },
            m => m.clone(),
        },
        size: o.size,
        targets: o.targets.iter().map(|t| we_output::Target { output: t.output.clone(), fps: o.fps, group: t.group }).collect(),
        pause: o.pause.clone(),
    };
    // what the desktop plays now (cover textures and media events of scripts); idle unless a wallpaper asks
    let media = we_media::Media::new();
    // with no sound output wanted, sound files are not even read (a long rain loop is tens of megabytes)
    let sounds_wanted = !o.audio.silent && o.audio.volume > 0.0;
    let env = RenderEnv { ctx: &ctx, opts: &o, audio: &audio, media: &media, sounds_wanted };
    let leases: Leases = RefCell::new((0..o.targets.len()).map(|_| None).collect());
    let last_generation = Cell::new(0u64);
    let next_generation = || {
        last_generation.set(last_generation.get() + 1);
        last_generation.get()
    };
    let lease_key = |ti: usize| dirs.borrow()[ti].to_string_lossy().into_owned();
    let frames = Cell::new(0u64);
    let frames_ref = &frames;
    let leases_ref = &leases;
    let rotations_ref = &rotations;
    // the renderer each spanned group currently shares (a group's outputs rebuild together)
    let groups: RefCell<HashMap<usize, Weak<RefCell<Shared>>>> = Default::default();
    let groups_ref = &groups;
    let result = we_output::run(
        &ctx,
        &cfg,
        |ti, size, span| {
            let project = load(&dirs.borrow()[ti])?;
            let scaling = o.targets[ti].scaling;
            // properties are read again on every (re)build, so a pause/resume or a change of the properties file
            // brings the wallpaper up with the current values
            let props_file = props::file_for(&project.dir);
            let seen = props_file.as_deref().and_then(props::stamp);
            // an output of a spanned group joins the group's renderer when there is one
            let group = o.targets[ti].group.filter(|_| span.is_some());
            if let (Some(sp), Some(out)) = (span, &o.targets[ti].output) {
                log::info!(
                    "{out}: part of a spanned wallpaper, canvas {}x{}, offset {},{}",
                    sp.canvas.0,
                    sp.canvas.1,
                    sp.offset.0,
                    sp.offset.1
                );
            }
            let key = lease_key(ti);
            let live_shared = group.and_then(|g| groups_ref.borrow().get(&g).and_then(Weak::upgrade));
            let shared = match live_shared {
                Some(s) => s,
                None => {
                    let built = env.build_shared(&project, props_file.as_deref(), &key, size, span, &o.targets[ti])?;
                    if let Some(g) = group {
                        groups_ref.borrow_mut().insert(g, Rc::downgrade(&built));
                    }
                    built
                }
            };
            // an output shows its wallpaper while it holds a lease: a paused or unloaded output releases it and the
            // music stops
            let generation = next_generation();
            if sounds_wanted {
                leases_ref.borrow_mut()[ti] = Some(SoundLease { generation, _lease: audio.lease(&key) });
            }
            let release = Release { leases: leases_ref, output: ti, generation };
            let mut presenter: Option<we_render::Presenter> = None;
            let dump = if ti == 0 { o.dump_frame.clone() } else { None };
            let fake = o.fake_cursor;
            let mut fake_sent = fake.is_none();
            let (duration, disable_mouse) = (o.duration, o.disable_mouse);
            let min_gap = 0.5 / o.fps.max(1.0);
            let mut last_props_check = Instant::now();
            let mut last_time: Option<f32> = None;
            Ok(Box::new(move |time: f32, swapchain: &mut we_output::Swapchain, pointer: &mut we_output::Pointer| {
                // the painter owns the release guard, so the sound stops when the painter is dropped
                let _ = &release;
                // a group rebuilds as a whole: when another output of it did (or its renderer is gone), so do we
                if let Some(g) = group {
                    let current = groups_ref.borrow().get(&g).and_then(Weak::upgrade);
                    if !current.is_some_and(|c| Rc::ptr_eq(&c, &shared)) {
                        return Ok(we_output::Flow::Reload);
                    }
                }
                let reload = |why: &str| {
                    log::info!("{why}");
                    if let Some(g) = group {
                        groups_ref.borrow_mut().remove(&g);
                    }
                    Ok(we_output::Flow::Reload)
                };
                // a playlist counts the time it was painted (a covered output waits) and moves on when it is up
                let dt = last_time.map_or(0.0, |last| time - last);
                last_time = Some(time);
                let due = rotations_ref.borrow_mut()[ti].as_mut().is_some_and(|r| r.tick(dt));
                if due && switch_ref(ti) {
                    return reload("playlist: next wallpaper");
                }
                if props_file.is_some() && last_props_check.elapsed() > Duration::from_secs(1) {
                    last_props_check = Instant::now();
                    if props_file.as_deref().and_then(props::stamp) != seen {
                        return reload("properties changed, reloading");
                    }
                }
                swapchain.wait_prev()?;
                let done = duration > 0.0 && time >= duration;
                let mut state = shared.borrow_mut();
                if presenter.as_ref().is_none_or(|p| (p.width, p.height) != (swapchain.extent.width, swapchain.extent.height)) {
                    presenter = None; // the old one goes before the new one is built
                    let region = span.map(|s| (s.canvas, s.offset));
                    presenter = Some(
                        state
                            .renderer
                            .presenter_region(swapchain.extent.width, swapchain.extent.height, scaling, region)
                            .map_err(anyhow::Error::msg)?,
                    );
                    if span.is_none() {
                        state.renderer.set_output(swapchain.extent.width, swapchain.extent.height, scaling);
                    }
                }
                // where this output's pixels are on the wallpaper's own canvas
                let (ox, oy) = span.map_or((0.0, 0.0), |s| (s.offset.0 as f64, s.offset.1 as f64));
                if !fake_sent {
                    if let Some((x, y)) = fake {
                        state.renderer.cursor_event(we_render::CursorKind::Move, x + ox, y + oy);
                    }
                    fake_sent = true;
                }
                for ev in pointer.events.drain(..) {
                    if disable_mouse {
                        continue;
                    }
                    state.renderer.cursor_event(cursor_kind(ev.kind), ev.x + ox, ev.y + oy);
                }
                // the outputs of a group share one scene clock and one render per frame, whichever of them asks first
                let now = if span.is_some() { state.created.elapsed().as_secs_f32() } else { time };
                if span.is_none() || state.last_render.is_none_or(|last| now - last >= min_gap) {
                    state.renderer.render_frame(now).map_err(anyhow::Error::msg)?;
                    state.last_render = Some(now);
                }
                let presenter = presenter.as_ref().unwrap();
                let renderer = &state.renderer;
                swapchain.present(|device, cmd, image, extent| {
                    presenter.record(renderer, cmd);
                    we_output::blit(device, cmd, presenter.out.image, (presenter.width, presenter.height), image, extent);
                })?;
                frames_ref.set(frames_ref.get() + 1);
                if done {
                    swapchain.wait_prev()?;
                    if let Some(path) = &dump {
                        save_frame(presenter, path)?;
                    }
                }
                Ok(if done { we_output::Flow::Stop } else { we_output::Flow::Continue })
            }) as we_output::Painter)
        },
        |ti, paused| {
            // a covered output stops its sounds (the lease is given back), a visible one gets them back
            let mut leases = leases.borrow_mut();
            if paused {
                leases[ti] = None;
            } else if sounds_wanted && leases[ti].is_none() {
                leases[ti] = Some(SoundLease { generation: next_generation(), _lease: audio.lease(&lease_key(ti)) });
            }
        },
    );
    eprintln!("{} | {} frames presented | validation errors {}", ctx.device_name, frames.get(), ctx.validation_errors());
    print_validation_log(&ctx);
    result
}
