//! Early CLI: content inspection + GPU smoke test. The upstream-compatible wallpaper
//! flags (`--screen-root`, `--bg`, ...) land here as the renderer grows.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};

mod playlist;
mod props;
mod show;
mod upstream;
use we_formats::{pkg::Package, project::Project, tex::Texture};

#[derive(Parser)]
#[command(
    version,
    about = "Educational Rust+Vulkan port of linux-wallpaperengine (https://github.com/Almamu/linux-wallpaperengine)",
    after_help = "Upstream-compatible usage: when the first argument is not a subcommand, the arguments are read like the\nupstream program's, e.g.\n  linux-wallpaperengine-rs --screen-root DP-4 --bg <id|path> --scaling fill --fps 30\n  linux-wallpaperengine-rs <id|path>                (preview in a window)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ScalingArg {
    Stretch,
    Fill,
    Fit,
    Default,
}

impl From<ScalingArg> for we_render::Scaling {
    fn from(a: ScalingArg) -> Self {
        match a {
            ScalingArg::Stretch => Self::Stretch,
            ScalingArg::Fill => Self::Fill,
            ScalingArg::Fit => Self::Fit,
            ScalingArg::Default => Self::Default,
        }
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ModeArg {
    Window,
    Layer,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print project.json basics and the file list of its package.
    Info { id_or_path: String },
    /// List the files in a .pkg.
    PkgLs { pkg: PathBuf },
    /// Extract one file from a .pkg to stdout.
    PkgCat { pkg: PathBuf, name: String },
    /// Describe a .tex inside a .pkg.
    TexInfo { pkg: PathBuf, name: String },
    /// Decode a .tex inside a .pkg (mip 0) to a PNG (debug aid).
    TexDump { pkg: PathBuf, name: String, out: PathBuf },
    /// Print the structure dump (same format as upstream `--dump-structure`).
    DumpStructure { id_or_path: String },
    /// Render one frame headlessly and save it as a PNG.
    Screenshot(ScreenshotArgs),
    /// Show a wallpaper on screen: a Wayland window or a wlr-layer-shell background surface.
    Run(RunArgs),
    /// Show or change a wallpaper's saved user properties; running wallpapers pick the change up within a second.
    SetProperty {
        id_or_path: String,
        /// `name=value` pairs; none lists the saved properties
        pairs: Vec<String>,
        /// Forget all saved properties of this wallpaper
        #[arg(long)]
        reset: bool,
    },
    /// List the Wayland outputs the compositor reports.
    Outputs,
    /// Headless Vulkan smoke test: clear to a colour and save a PNG.
    GpuClear {
        out: PathBuf,
        #[arg(long, default_value_t = 256)]
        width: u32,
        #[arg(long, default_value_t = 144)]
        height: u32,
    },
}

#[derive(clap::Args)]
struct ScreenshotArgs {
    id_or_path: String,
    out: PathBuf,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 720)]
    height: u32,
    /// Scene time in seconds (fixed, for reproducible output).
    #[arg(long, default_value_t = 0.0)]
    time: f32,
    /// `--set-property name=value` (repeatable)
    #[arg(long = "set-property")]
    props: Vec<String>,
    /// Only render this object id (debug)
    #[arg(long)]
    object: Option<i32>,
    #[arg(long = "skip-object")]
    skip_object: Vec<i32>,
    #[arg(long = "skip-effect")]
    skip_effect: Vec<i32>,
    /// Skip particle systems (debug)
    #[arg(long)]
    no_particles: bool,
    /// Pointer position in output pixels (`X,Y`, top-left origin) fed to scripts before rendering
    #[arg(long)]
    cursor: Option<String>,
    /// Render only each image's base material (no effects)
    #[arg(long)]
    base_only: bool,
    /// GPU name substring (default: best discrete)
    #[arg(long)]
    gpu: Option<String>,
    /// How the scene maps onto the output (as upstream's --scaling)
    #[arg(long, value_enum, default_value_t = ScalingArg::Default)]
    scaling: ScalingArg,
}

#[derive(clap::Args)]
struct RunArgs {
    id_or_path: String,
    /// `window` (default) or `layer` (background layer of the compositor)
    #[arg(long, value_enum, default_value_t = ModeArg::Window)]
    mode: ModeArg,
    /// Output connector name for `--mode layer` (e.g. DP-4); default: compositor's choice
    #[arg(long)]
    output: Option<String>,
    /// wlr-layer-shell layer for `--mode layer`: background, bottom, top, overlay
    #[arg(long, default_value = "bottom")]
    layer: we_output::LayerKind,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 720)]
    height: u32,
    #[arg(long, default_value_t = 30.0)]
    fps: f32,
    /// Quit after this many seconds (0 = run until closed)
    #[arg(long, default_value_t = 0.0)]
    duration: f32,
    /// Save the last presented frame to this PNG when quitting
    #[arg(long)]
    dump_frame: Option<PathBuf>,
    #[arg(long = "set-property")]
    props: Vec<String>,
    /// Volume of the wallpaper's sounds, 0-128 (as upstream)
    #[arg(long, default_value_t = 15)]
    volume: u32,
    /// Play no sound
    #[arg(long)]
    silent: bool,
    #[arg(long)]
    no_particles: bool,
    /// Enable the Vulkan validation layer (slow; for development)
    #[arg(long)]
    validate: bool,
    /// Pretend the pointer sits at this output pixel (`X,Y`, top-left origin); for testing scripts
    #[arg(long)]
    fake_cursor: Option<String>,
    /// Internal render scale (0 = auto: match output resolution, 1 = full scene resolution)
    #[arg(long, default_value_t = 0.0)]
    render_scale: f32,
    #[arg(long)]
    gpu: Option<String>,
    #[arg(long, value_enum, default_value_t = ScalingArg::Default)]
    scaling: ScalingArg,
}

fn run_cmd(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Info { id_or_path } => info(&id_or_path)?,
        Cmd::PkgLs { pkg } => {
            for e in Package::open(pkg)?.entries {
                println!("{:>10}  {}", e.length, e.name);
            }
        }
        Cmd::PkgCat { pkg, name } => {
            use std::io::Write;
            std::io::stdout().write_all(&Package::open(pkg)?.read(&name)?)?;
        }
        Cmd::TexInfo { pkg, name } => tex_info(pkg, &name)?,
        Cmd::TexDump { pkg, name, out } => tex_dump(pkg, &name, out)?,
        Cmd::DumpStructure { id_or_path } => {
            let dir = we_scene::resolve_project(&id_or_path).context("wallpaper not found")?;
            let w = we_scene::Wallpaper::load(&dir, we_scene::default_assets_dir().as_deref(), &[])?;
            print!("{}", we_scene::dump::dump(&w));
        }
        Cmd::Screenshot(args) => screenshot_cmd(args)?,
        Cmd::SetProperty { id_or_path, pairs, reset } => set_property(&id_or_path, &pairs, reset)?,
        Cmd::Outputs => {
            for o in we_output::list_outputs()? {
                println!("{o}");
            }
        }
        Cmd::Run(args) => run_wallpaper(args)?,
        Cmd::GpuClear { out, width, height } => gpu_clear(&out, width, height)?,
    }
    Ok(())
}

fn info(id_or_path: &str) -> Result<()> {
    let dir = we_scene::resolve_project(id_or_path).context("wallpaper not found")?;
    let p = Project::load(dir.join("project.json"))?;
    println!("title: {}\ntype:  {}\nfile:  {}", p.title.unwrap_or_default(), p.kind.unwrap_or_default(), p.file.unwrap_or_default());
    if let Some(pkg) = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "pkg")) {
        let pkg = Package::open(&pkg)?;
        println!("package: {} ({} files)", pkg.version, pkg.entries.len());
    }
    Ok(())
}

fn tex_info(pkg: PathBuf, name: &str) -> Result<()> {
    let t = Texture::parse(&Package::open(pkg)?.read(name)?)?;
    println!(
        "format {:?}  {}x{} (canvas {}x{})  flags {:#x}  container {}  fif {}  images {}  mips {:?}  frames {}",
        t.format,
        t.width,
        t.height,
        t.texture_width,
        t.texture_height,
        t.flags,
        t.container,
        t.free_image_format,
        t.images.len(),
        t.images.first().map(|m| m.iter().map(|x| (x.width, x.height)).collect::<Vec<_>>()),
        t.frames.len()
    );
    Ok(())
}

fn tex_dump(pkg: PathBuf, name: &str, out: PathBuf) -> Result<()> {
    let t = Texture::parse(&Package::open(pkg)?.read(name)?)?;
    let d = we_render::textures::decode(&t).map_err(anyhow::Error::msg)?;
    let (w, h, bytes) = &d.mips[0];
    eprintln!("{:?} {}x{} {} bytes", d.format, w, h, bytes.len());
    match d.format {
        ash::vk::Format::R8G8B8A8_UNORM => image::RgbaImage::from_raw(*w, *h, bytes.clone()).context("size")?.save(out)?,
        ash::vk::Format::R8_UNORM => image::GrayImage::from_raw(*w, *h, bytes.clone()).context("size")?.save(out)?,
        f => anyhow::bail!("unsupported dump format {f:?}"),
    }
    Ok(())
}

/// `set-property`: show, change or forget the saved user properties of a wallpaper.
fn set_property(id_or_path: &str, pairs: &[String], reset: bool) -> Result<()> {
    let dir = we_scene::resolve_project(id_or_path).context("wallpaper not found")?;
    let file = props::file_for(&dir).context("no config directory")?;
    if reset {
        match std::fs::remove_file(&file) {
            Ok(()) => eprintln!("removed {}", file.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    } else if pairs.is_empty() {
        for (k, v) in props::load(&file) {
            println!("{k}={v}");
        }
    } else {
        let parsed = parse_props(pairs);
        anyhow::ensure!(parsed.len() == pairs.len(), "expected name=value pairs");
        let known = known_properties(&dir);
        for (k, _) in &parsed {
            if !known.is_empty() && !known.contains(k) {
                eprintln!("warning: {k:?} is not a property of this wallpaper (known: {})", known.join(", "));
            }
        }
        props::set(&file, &parsed)?;
        eprintln!("saved to {}", file.display());
    }
    Ok(())
}

fn screenshot_cmd(args: ScreenshotArgs) -> Result<()> {
    env_logger::init();
    screenshot(Shot {
        id_or_path: args.id_or_path,
        out: args.out,
        width: args.width,
        height: args.height,
        time: args.time,
        overrides: parse_props(&args.props),
        debug: show::Debug {
            base_only: args.base_only,
            only_object: args.object,
            skip_objects: args.skip_object,
            skip_effects: args.skip_effect,
        },
        no_particles: args.no_particles,
        cursor: args.cursor.as_deref().and_then(parse_xy),
        gpu: args.gpu,
        scaling: args.scaling.into(),
        assets: None,
        hwdec: None,
    })
}

fn run_wallpaper(args: RunArgs) -> Result<()> {
    env_logger::init();
    let mode = match args.mode {
        ModeArg::Window => we_output::Mode::Window { title: String::new() },
        ModeArg::Layer => we_output::Mode::Layer { layer: args.layer },
    };
    show::show(show::ShowOpts {
        mode,
        size: (args.width, args.height),
        targets: vec![show::ShowTarget { output: args.output, bg: args.id_or_path, scaling: args.scaling.into(), ..Default::default() }],
        fps: args.fps,
        pause: Default::default(),
        assets: None,
        props: parse_props(&args.props),
        no_particles: args.no_particles,
        disable_mouse: false,
        disable_parallax: false,
        validate: args.validate,
        gpu: args.gpu,
        render_scale: args.render_scale,
        debug: Default::default(),
        fake_cursor: args.fake_cursor.as_deref().and_then(parse_xy),
        duration: args.duration,
        dump_frame: args.dump_frame,
        audio: we_audio::Options { volume: volume_of(args.volume), silent: args.silent, ..Default::default() },
        hwdec: None,
    })
}

/// The 0-128 volume of the command line (as upstream) as a factor.
fn volume_of(volume: u32) -> f32 {
    volume.min(128) as f32 / 128.0
}

fn gpu_clear(out: &Path, width: u32, height: u32) -> Result<()> {
    let ctx = we_gpu::Context::new(&we_gpu::ContextOptions { validation: true, device_hint: None, ..Default::default() })?;
    let target = we_gpu::OffscreenTarget::new(&ctx, width, height)?;
    target.clear([0.1, 0.4, 0.8, 1.0])?;
    let rgba = target.read_rgba(ash::vk::ImageLayout::TRANSFER_SRC_OPTIMAL)?;
    image::RgbaImage::from_raw(width, height, rgba).context("bad buffer")?.save(out)?;
    eprintln!("device: {} | validation errors: {} | wrote {}", ctx.device_name, ctx.validation_errors(), out.display());
    Ok(())
}

fn parse_props(props: &[String]) -> Vec<(String, String)> {
    props.iter().filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Names of the user properties declared in project.json.
fn known_properties(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("project.json")).unwrap_or_default();
    let j: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_default();
    j.pointer("/general/properties")
        .and_then(|p| p.as_object())
        .map(|p| p.iter().filter(|(_, d)| d.get("type").and_then(|t| t.as_str()) != Some("group")).map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

/// `X,Y`
fn parse_xy(s: &str) -> Option<(f64, f64)> {
    let (x, y) = s.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

struct Shot {
    id_or_path: String,
    out: PathBuf,
    width: u32,
    height: u32,
    time: f32,
    overrides: Vec<(String, String)>,
    debug: show::Debug,
    no_particles: bool,
    cursor: Option<(f64, f64)>,
    gpu: Option<String>,
    scaling: we_render::Scaling,
    assets: Option<PathBuf>,
    hwdec: Option<String>,
}

/// CPU seconds this process has used so far (user + system time of `/proc/self/stat`, in 1/100 s ticks).
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // the fields after the command name, which is in parentheses and may contain spaces
    let fields: Vec<&str> = stat.rsplit_once(')').map(|(_, rest)| rest.split_whitespace().collect()).unwrap_or_default();
    let ticks = |index: usize| fields.get(index).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    (ticks(11) + ticks(12)) / 100.0
}

/// Debug aid (`WE_DEBUG_BENCH_FRAMES`): render consecutive frames at 24 fps scene time and report the CPU time per frame.
fn bench_frames(renderer: &mut we_render::Renderer, frames: u32) -> Result<()> {
    renderer.render_frame(0.0).map_err(anyhow::Error::msg)?;
    let (cpu_before, started) = (cpu_seconds(), std::time::Instant::now());
    for i in 1..=frames {
        renderer.render_frame(i as f32 / 24.0).map_err(anyhow::Error::msg)?;
    }
    let (cpu, wall) = (cpu_seconds() - cpu_before, started.elapsed().as_secs_f64());
    eprintln!("bench: {frames} frames, cpu {:.3} ms/frame, wall {:.3} ms/frame", cpu / frames as f64 * 1e3, wall / frames as f64 * 1e3);
    Ok(())
}

/// Render one frame headlessly and save it as a PNG.
fn screenshot(shot: Shot) -> Result<()> {
    let dir = we_scene::resolve_project(&shot.id_or_path).context("wallpaper not found")?;
    let assets = shot.assets.or_else(we_scene::default_assets_dir);
    let vfs = we_scene::Vfs::for_project(&dir, assets.as_deref())?;
    let wallpaper = we_scene::Wallpaper::load_with(&vfs, &dir, &shot.overrides)?;
    let ctx = we_gpu::Context::new(&we_gpu::ContextOptions {
        validation: std::env::var_os("WE_DEBUG_BENCH_FRAMES").is_none(),
        device_hint: shot.gpu,
        restrict_drivers: true,
        ..Default::default()
    })?;
    let render_options = we_render::RenderOptions {
        overrides: shot.overrides,
        output_size: (shot.width, shot.height),
        base_only: shot.debug.base_only,
        only_object: shot.debug.only_object,
        skip_objects: shot.debug.skip_objects,
        skip_effects: shot.debug.skip_effects,
        no_particles: shot.no_particles,
        shader_cache: show::shader_cache_dir(),
        project_dir: Some(dir),
        hwdec: shot.hwdec,
        ..Default::default()
    };
    let mut renderer = we_render::Renderer::new(&ctx, &vfs, &wallpaper, &render_options).map_err(anyhow::Error::msg)?;
    renderer.set_output(shot.width, shot.height, shot.scaling);
    if let Some((x, y)) = shot.cursor {
        renderer.cursor_event(we_render::CursorKind::Move, x, y);
    }
    if let Some(frames) = std::env::var("WE_DEBUG_BENCH_FRAMES").ok().and_then(|v| v.parse::<u32>().ok()) {
        bench_frames(&mut renderer, frames)?;
    }
    if let Some(secs) = std::env::var("WE_DEBUG_VIDEO_WAIT").ok().and_then(|v| v.parse::<f32>().ok()) {
        // debug aid: let a video wallpaper play on before the frame is taken, then report what the decoder did
        std::thread::sleep(std::time::Duration::from_secs_f32(secs));
        renderer.render_frame(shot.time).map_err(anyhow::Error::msg)?;
        if let Some((frames, dropped)) = renderer.video_stats() {
            eprintln!("video: {frames} frames decoded, {dropped} never shown");
        }
    }
    let frame = renderer.screenshot(shot.time, shot.width, shot.height, shot.scaling).map_err(anyhow::Error::msg)?;
    frame.save(&shot.out)?;
    eprintln!(
        "{} | images {}/{} rendered, {} passes, validation errors {}{}",
        ctx.device_name,
        renderer.stats.images_rendered,
        renderer.stats.images_total,
        renderer.stats.passes,
        ctx.validation_errors(),
        if renderer.stats.images_skipped.is_empty() {
            String::new()
        } else {
            format!("\nskipped:\n  {}", renderer.stats.images_skipped.join("\n  "))
        }
    );
    show::print_validation_log(&ctx);
    drop(renderer);
    Ok(())
}

const SUBCOMMANDS: [&str; 14] = [
    "info",
    "pkg-ls",
    "pkg-cat",
    "tex-info",
    "tex-dump",
    "dump-structure",
    "screenshot",
    "run",
    "set-property",
    "outputs",
    "gpu-clear",
    "help",
    "-h",
    "--help",
];

/// Anything that is not one of our subcommands is read as a upstream command line.
fn is_upstream_style(args: &[String]) -> bool {
    args.first().is_some_and(|a| !SUBCOMMANDS.contains(&a.as_str()) && a != "-V" && a != "--version")
}

fn main() -> Result<()> {
    // Keep big buffers (decoded textures) out of the brk heap: with the default dynamic threshold they end up there
    // after the first free and fragment it, so the memory never goes back to the OS.
    unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024) };
    let mut raw: Vec<String> = std::env::args().skip(1).collect();
    disable_fast_noise(&mut raw);
    let args = raw;
    if is_upstream_style(&args) {
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
        let st = upstream::parse(args).map_err(|e| anyhow::anyhow!("{e} (see --help)"))?;
        return upstream_main(&st);
    }
    run_cmd(Cli::try_parse_from(std::iter::once(String::from("linux-wallpaperengine-rs")).chain(args)).unwrap_or_else(|e| e.exit()).cmd)
}

/// `--disable-fast-noise` (repeatable, anywhere on the command line, any mode) selects the slower reference curl noise
/// that the goldens were first built with, instead of the default analytic-gradient noise.
fn disable_fast_noise(args: &mut Vec<String>) {
    let before = args.len();
    args.retain(|a| a != "--disable-fast-noise");
    if args.len() != before {
        we_particles::set_fast_noise(false);
    }
}

fn scaling_of(s: Option<&str>) -> we_render::Scaling {
    match s {
        Some("stretch") => we_render::Scaling::Stretch,
        Some("fill") => we_render::Scaling::Fill,
        Some("fit") => we_render::Scaling::Fit,
        _ => we_render::Scaling::Default,
    }
}

/// `--list-properties`, formatted like upstream: one block per user property.
fn list_properties(id_or_path: &str) -> Result<()> {
    let dir = we_scene::resolve_project(id_or_path).context("wallpaper not found")?;
    let text = std::fs::read_to_string(dir.join("project.json"))?;
    let j: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    let Some(props) = j.pointer("/general/properties").and_then(|p| p.as_object()) else { return Ok(()) };
    let mut v: Vec<_> = props.iter().collect();
    v.sort_by_key(|(_, d)| d.get("order").and_then(|o| o.as_i64()).unwrap_or(0));
    for (name, d) in v {
        let ty = d.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if ty == "group" {
            continue;
        }
        println!("{name} - {ty}");
        if let Some(t) = d.get("text").and_then(|t| t.as_str()) {
            println!("\tText: {t}");
        }
        for k in ["min", "max", "step"] {
            if let Some(x) = d.get(k) {
                println!("\t{}: {x}", k[..1].to_uppercase() + &k[1..]);
            }
        }
        if let Some(x) = d.get("value") {
            println!("\tValue: {}", x.as_str().map(String::from).unwrap_or_else(|| x.to_string()));
        }
        if let Some(opts) = d.get("options").and_then(|o| o.as_array()) {
            for o in opts {
                println!(
                    "\tOption: {} = {}",
                    o.get("label").and_then(|l| l.as_str()).unwrap_or(""),
                    o.get("value").map(|v| v.to_string()).unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}

fn clamp_of(s: Option<&str>) -> we_render::Clamp {
    match s {
        Some("border") => we_render::Clamp::Border,
        Some("repeat") => we_render::Clamp::Repeat,
        _ => we_render::Clamp::Edge,
    }
}

/// A target for `s`, falling back to the settings given before any screen.
fn target_of(s: &upstream::Screen, d: &upstream::Screen) -> Result<show::ShowTarget> {
    let playlist = s.playlist.as_deref().or(if s.bg.is_none() { d.playlist.as_deref() } else { None });
    let playlist = playlist.map(playlist::find).transpose()?;
    let bg = match (&s.bg, &d.bg, &playlist) {
        (_, _, Some(_)) => String::new(),
        (Some(b), _, None) | (None, Some(b), None) => b.clone(),
        _ => anyhow::bail!("no background for {:?}", s.name),
    };
    Ok(show::ShowTarget {
        output: s.name.clone(),
        bg,
        scaling: scaling_of(s.scaling.as_deref().or(d.scaling.as_deref())),
        clamp: clamp_of(s.clamp.as_deref().or(d.clamp.as_deref())),
        playlist,
        group: s.group,
    })
}

/// `--render-debug` values: `base-only`, `object=ID`, `skip-object=ID`, `skip-effect=ID`.
fn render_debug(flags: &[String]) -> show::Debug {
    let mut debug = show::Debug::default();
    for flag in flags {
        match flag.split_once('=') {
            _ if flag == "base-only" => debug.base_only = true,
            Some(("object", n)) => debug.only_object = n.parse().ok(),
            Some(("skip-object", n)) => debug.skip_objects.extend(n.parse::<i32>().ok()),
            Some(("skip-effect", n)) => debug.skip_effects.extend(n.parse::<i32>().ok()),
            _ => log::warn!("--render-debug {flag}: not supported, ignored"),
        }
    }
    debug
}

/// Size of the `--window X x Y x W x H` geometry (`XxYxWxH`).
fn window_size(geometry: &str) -> Option<(u32, u32)> {
    let parts: Vec<u32> = geometry.split('x').filter_map(|n| n.parse().ok()).collect();
    (parts.len() == 4).then(|| (parts[2], parts[3]))
}

/// Window size when `--window` gives none.
const DEFAULT_WINDOW_SIZE: (u32, u32) = (1280, 720);
/// Size requested for layer surfaces, and of the `--screenshot` of the upstream-style command line.
const LAYER_SURFACE_SIZE: (u32, u32) = (1920, 1080);

fn upstream_main(st: &upstream::Upstream) -> Result<()> {
    // backgrounds that were named, in command-line order
    let all_bgs = || st.screens.iter().filter_map(|s| s.bg.clone()).chain(st.default.bg.clone()).collect::<Vec<_>>();
    if st.list_properties {
        for bg in all_bgs() {
            list_properties(&bg)?;
        }
        return Ok(());
    }
    if st.dump_structure {
        for bg in all_bgs() {
            run_cmd(Cmd::DumpStructure { id_or_path: bg })?;
        }
        return Ok(());
    }
    let debug = render_debug(&st.render_debug);
    let default_scaling = scaling_of(st.default.scaling.as_deref());
    if let Some(out) = &st.screenshot {
        let bg = st.screens.iter().find_map(|s| s.bg.clone()).or(st.default.bg.clone()).context("--screenshot needs a background")?;
        return screenshot(Shot {
            id_or_path: bg,
            out: out.clone(),
            width: LAYER_SURFACE_SIZE.0,
            height: LAYER_SURFACE_SIZE.1,
            // frames to wait → scene time
            time: st.screenshot_delay as f32 / st.fps.max(1.0),
            overrides: st.properties.clone(),
            debug,
            no_particles: st.disable_particles,
            cursor: None,
            gpu: None,
            scaling: default_scaling,
            assets: st.assets_dir.clone(),
            hwdec: st.hwdec.clone(),
        });
    }

    let (mode, size, targets) = if st.screens.is_empty() {
        if st.default.bg.is_none() && st.default.playlist.is_none() {
            anyhow::bail!("no background given (see --help)");
        }
        let size = st.windows.first().and_then(|geometry| window_size(geometry)).unwrap_or(DEFAULT_WINDOW_SIZE);
        (we_output::Mode::Window { title: String::new() }, size, vec![target_of(&st.default, &st.default)?])
    } else {
        let layer: we_output::LayerKind = st.layer.parse().map_err(anyhow::Error::msg)?;
        let targets = st.screens.iter().map(|s| target_of(s, &st.default)).collect::<Result<Vec<_>>>()?;
        (we_output::Mode::Layer { layer }, LAYER_SURFACE_SIZE, targets)
    };
    show::show(show::ShowOpts {
        mode,
        size,
        targets,
        fps: st.fps,
        pause: we_output::PausePolicy {
            enabled: !st.no_fullscreen_pause,
            unload: !st.no_unload_on_pause,
            only_active: st.fullscreen_pause_only_active,
            ignore_app_ids: st.fullscreen_pause_ignore_appids.clone(),
        },
        assets: st.assets_dir.clone(),
        props: st.properties.clone(),
        no_particles: st.disable_particles,
        disable_mouse: st.disable_mouse,
        disable_parallax: st.disable_parallax,
        validate: std::env::var_os("WE_DEBUG_VALIDATION").is_some(),
        gpu: None,
        render_scale: 0.0,
        debug,
        fake_cursor: None,
        duration: std::env::var("WE_DEBUG_DURATION").ok().and_then(|d| d.parse().ok()).unwrap_or(0.0),
        dump_frame: None,
        audio: we_audio::Options {
            volume: volume_of(st.volume),
            silent: st.silent,
            automute: !st.noautomute,
            processing: !st.no_audio_processing,
        },
        hwdec: st.hwdec.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::disable_fast_noise;

    #[test]
    fn the_flag_is_removed_wherever_it_appears() {
        let mut args: Vec<String> = ["--screen-root", "DP-4", "--disable-fast-noise", "--bg", "1"].map(String::from).to_vec();
        disable_fast_noise(&mut args);
        assert_eq!(args, ["--screen-root", "DP-4", "--bg", "1"]);
        let mut none: Vec<String> = vec!["run".into(), "1".into()];
        disable_fast_noise(&mut none);
        assert_eq!(none, ["run", "1"]);
    }
}
