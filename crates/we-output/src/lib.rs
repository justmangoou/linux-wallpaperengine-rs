//! On-screen output: a Wayland window (xdg-shell) or background surfaces (wlr-layer-shell), one per
//! target output, each with its own Vulkan swapchain. Frames are paced by compositor frame callbacks
//! plus a per-target fps cap; surfaces hidden behind a fullscreen window stop rendering entirely.
//! Outputs may come and go while running (hot-plug).

mod swapchain;
mod toplevel;

pub use swapchain::{blit, Swapchain};

use anyhow::{anyhow, Result};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    reexports::{
        client::{
            globals::{registry_queue_init, GlobalList},
            protocol::{wl_output, wl_pointer, wl_seat, wl_surface},
            Connection, EventQueue, Proxy, QueueHandle,
        },
        protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        pointer::{PointerEvent as SctkPointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
};
use std::time::{Duration, Instant};
use we_gpu::Context;

/// wlr-layer-shell layer (upstream's `--layer`; upstream defaults to `bottom`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LayerKind {
    Background,
    #[default]
    Bottom,
    Top,
    Overlay,
}

impl std::str::FromStr for LayerKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "background" => Ok(Self::Background),
            "bottom" => Ok(Self::Bottom),
            "top" => Ok(Self::Top),
            "overlay" => Ok(Self::Overlay),
            _ => Err(format!("unknown layer {s:?} (background, bottom, top, overlay)")),
        }
    }
}

impl From<LayerKind> for Layer {
    fn from(l: LayerKind) -> Self {
        match l {
            LayerKind::Background => Layer::Background,
            LayerKind::Bottom => Layer::Bottom,
            LayerKind::Top => Layer::Top,
            LayerKind::Overlay => Layer::Overlay,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Mode {
    /// A normal desktop window (one target; its `output` is ignored).
    Window { title: String },
    /// Wallpaper surfaces on a layer, one per target.
    Layer { layer: LayerKind },
}

/// One wallpaper surface: the output it lives on and its frame cap.
#[derive(Clone, Debug)]
pub struct Target {
    /// Connector name such as `DP-4`. The surface appears when that output does (and again after a re-plug);
    /// `None` lets the compositor pick.
    pub output: Option<String>,
    pub fps: f32,
    /// Targets with the same group number show one wallpaper spanned across their outputs (see [`Span`]).
    pub group: Option<usize>,
}

/// The share of a spanned wallpaper that one output shows, in pixels of the `canvas` that covers all outputs of the
/// group (the bounding box of their positions in the compositor's layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub canvas: (u32, u32),
    pub offset: (u32, u32),
}

/// An output as laid out by the compositor: logical position and size, and its scale factor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub pos: (i32, i32),
    pub size: (i32, i32),
    pub scale: i32,
}

/// Where member `index` of `members` sits on the canvas that covers all of them. The canvas is in pixels of the
/// densest member, so no output is shown at less than its own resolution.
pub fn span_layout(members: &[Placed], index: usize) -> Span {
    let left = members.iter().map(|m| m.pos.0).min().unwrap_or(0);
    let top = members.iter().map(|m| m.pos.1).min().unwrap_or(0);
    let right = members.iter().map(|m| m.pos.0 + m.size.0).max().unwrap_or(0);
    let bottom = members.iter().map(|m| m.pos.1 + m.size.1).max().unwrap_or(0);
    let k = members.iter().map(|m| m.scale.max(1)).max().unwrap_or(1);
    let me = members[index];
    Span {
        canvas: (((right - left) * k).max(1) as u32, ((bottom - top) * k).max(1) as u32),
        offset: (((me.pos.0 - left) * k).max(0) as u32, ((me.pos.1 - top) * k).max(0) as u32),
    }
}

/// When to stop rendering because a fullscreen window hides the wallpaper (layer mode only).
#[derive(Clone, Debug)]
pub struct PausePolicy {
    pub enabled: bool,
    /// Drop the renderer (GPU memory) while paused and rebuild it on resume.
    pub unload: bool,
    /// Only a *focused* fullscreen window pauses.
    pub only_active: bool,
    /// Fullscreen windows whose app id contains one of these never pause.
    pub ignore_app_ids: Vec<String>,
}

impl Default for PausePolicy {
    fn default() -> Self {
        Self { enabled: true, unload: true, only_active: false, ignore_app_ids: vec![] }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    /// Initial / fallback size.
    pub size: (u32, u32),
    pub targets: Vec<Target>,
    pub pause: PausePolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Move,
    Down,
    Up,
}

/// A pointer event on the surface; coordinates are surface pixels (top-left origin).
#[derive(Clone, Copy, Debug)]
pub struct PointerEvent {
    pub kind: PointerKind,
    pub x: f64,
    pub y: f64,
}

/// Pointer events received since the painter last drained them.
#[derive(Default, Debug)]
pub struct Pointer {
    pub events: Vec<PointerEvent>,
}

/// The live Wayland objects of one target.
struct Surf {
    surface: wl_surface::WlSurface,
    #[allow(dead_code)] // owned so the role object lives (and is destroyed) with the surface
    layer: Option<LayerSurface>,
    #[allow(dead_code)]
    window: Option<Window>,
    output: Option<wl_output::WlOutput>,
    size: Option<(u32, u32)>,
    configured: bool,
    /// A frame callback arrived (or the first configure): the compositor wants another frame.
    ready: bool,
    closed: bool,
    paused: bool,
    pointer: Pointer,
}

struct Slot {
    target: Target,
    surf: Option<Surf>,
    /// Do not try to (re)create before this moment (after the compositor closed the surface).
    retry_at: Option<Instant>,
}

struct App {
    registry: RegistryState,
    outputs: OutputState,
    seat: SeatState,
    compositor: CompositorState,
    layer_shell: Option<LayerShell>,
    xdg: Option<XdgShell>,
    mode: Mode,
    pause: PausePolicy,
    toplevels: toplevel::Toplevels,
    pointer_dev: Option<wl_pointer::WlPointer>,
    debug_pointer: bool,
    debug_toplevels: bool,
    slots: Vec<Slot>,
    exit: bool,
}

impl App {
    fn new(globals: &GlobalList, qh: &QueueHandle<App>, cfg: &Config) -> Result<Self> {
        let compositor = CompositorState::bind(globals, qh).map_err(|e| anyhow!("wl_compositor: {e}"))?;
        let (layer_shell, xdg) = match cfg.mode {
            Mode::Layer { .. } => {
                (Some(LayerShell::bind(globals, qh).map_err(|e| anyhow!("compositor lacks wlr-layer-shell: {e}"))?), None)
            }
            Mode::Window { .. } => (None, Some(XdgShell::bind(globals, qh).map_err(|e| anyhow!("xdg_wm_base: {e}"))?)),
        };
        let mut app = Self {
            registry: RegistryState::new(globals),
            outputs: OutputState::new(globals, qh),
            seat: SeatState::new(globals, qh),
            compositor,
            layer_shell,
            xdg,
            mode: cfg.mode.clone(),
            pause: cfg.pause.clone(),
            toplevels: Default::default(),
            pointer_dev: None,
            debug_pointer: std::env::var_os("WE_DEBUG_POINTER").is_some(),
            debug_toplevels: std::env::var_os("WE_DEBUG_TOPLEVELS").is_some(),
            slots: cfg.targets.iter().map(|t| Slot { target: t.clone(), surf: None, retry_at: None }).collect(),
            exit: false,
        };
        if matches!(cfg.mode, Mode::Layer { .. }) && cfg.pause.enabled {
            // optional protocol: without it nothing ever pauses
            match globals.bind::<ZwlrForeignToplevelManagerV1, _, _>(qh, 1..=3, ()) {
                Ok(_) => app.toplevels.bound = true,
                Err(e) => log::warn!("no zwlr_foreign_toplevel_manager_v1 ({e}); fullscreen pause disabled"),
            }
        }
        Ok(app)
    }

    fn output_name(&self, o: &wl_output::WlOutput) -> Option<String> {
        self.outputs.info(o).and_then(|i| i.name)
    }

    fn output_by_name(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.outputs.outputs().find(|o| self.output_name(o).as_deref() == Some(name))
    }

    /// The share of its group's canvas that target `i` shows, once every member's output is known.
    fn span_of(&self, i: usize) -> Option<Span> {
        let group = self.slots[i].target.group?;
        let members: Vec<usize> = (0..self.slots.len()).filter(|&j| self.slots[j].target.group == Some(group)).collect();
        let placed = members
            .iter()
            .map(|&j| {
                let name = self.slots[j].target.output.as_deref()?;
                let info = self.outputs.info(&self.output_by_name(name)?)?;
                Some(Placed { pos: info.logical_position?, size: info.logical_size?, scale: info.scale_factor })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(span_layout(&placed, members.iter().position(|&j| j == i)?))
    }

    fn slot_of(&self, s: &wl_surface::WlSurface) -> Option<usize> {
        self.slots.iter().position(|sl| sl.surf.as_ref().is_some_and(|f| &f.surface == s))
    }

    /// Create the surface of every target whose output is present and which has none yet.
    fn ensure_surfaces(&mut self, qh: &QueueHandle<App>) {
        let now = Instant::now();
        for i in 0..self.slots.len() {
            if self.slots[i].surf.is_some() || self.slots[i].retry_at.is_some_and(|t| now < t) {
                continue;
            }
            let surface = self.compositor.create_surface(qh);
            let mut output = None;
            let (mut layer, mut window) = (None, None);
            match self.mode.clone() {
                Mode::Window { title } => {
                    let w = self.xdg.as_ref().unwrap().create_window(surface.clone(), WindowDecorations::ServerDefault, qh);
                    w.set_title(title);
                    w.set_app_id("linux-wallpaperengine-rs");
                    if std::env::var_os("WE_DEBUG_FULLSCREEN").is_some() {
                        w.set_fullscreen(None);
                    }
                    w.commit();
                    window = Some(w);
                }
                Mode::Layer { layer: kind } => {
                    if let Some(name) = self.slots[i].target.output.clone() {
                        match self.output_by_name(&name) {
                            Some(o) => output = Some(o),
                            None => continue, // not plugged in (yet)
                        }
                    }
                    let l = self.layer_shell.as_ref().unwrap().create_layer_surface(
                        qh,
                        surface.clone(),
                        kind.into(),
                        Some("linux-wallpaperengine-rs"),
                        output.as_ref(),
                    );
                    l.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
                    l.set_exclusive_zone(-1);
                    l.set_keyboard_interactivity(KeyboardInteractivity::None);
                    l.set_size(0, 0);
                    l.commit();
                    layer = Some(l);
                }
            }
            log::info!("surface for {:?} created", self.slots[i].target.output);
            self.slots[i].surf = Some(Surf {
                surface,
                layer,
                window,
                output,
                size: None,
                configured: false,
                ready: false,
                closed: false,
                paused: false,
                pointer: Pointer::default(),
            });
            // a fullscreen window may already cover the new surface
            self.toplevels.dirty = true;
        }
    }

    fn recompute_pause(&mut self) {
        self.toplevels.dirty = false;
        for sl in &mut self.slots {
            if let Some(s) = &mut sl.surf {
                let paused =
                    self.pause.enabled && self.toplevels.covers(s.output.as_ref(), self.pause.only_active, &self.pause.ignore_app_ids);
                if paused != s.paused {
                    log::info!("{:?}: {}", sl.target.output, if paused { "covered, pausing" } else { "visible again, resuming" });
                }
                s.paused = paused;
            }
        }
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(i) = self.slot_of(surface) {
            self.slots[i].surf.as_mut().unwrap().ready = true;
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, o: wl_output::WlOutput) {
        for sl in &mut self.slots {
            if let Some(s) = sl.surf.as_mut().filter(|s| s.output.as_ref() == Some(&o)) {
                s.closed = true;
            }
        }
        self.toplevels.dirty = true;
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, w: &Window, c: WindowConfigure, _: u32) {
        if let Some(i) = self.slot_of(w.wl_surface()) {
            let s = self.slots[i].surf.as_mut().unwrap();
            if let (Some(w), Some(h)) = c.new_size {
                s.size = Some((w.get(), h.get()));
            }
            s.configured = true;
            s.ready = true;
        }
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, l: &LayerSurface) {
        if let Some(i) = self.slot_of(l.wl_surface()) {
            self.slots[i].surf.as_mut().unwrap().closed = true;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, l: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        if let Some(i) = self.slot_of(l.wl_surface()) {
            let s = self.slots[i].surf.as_mut().unwrap();
            if c.new_size.0 > 0 && c.new_size.1 > 0 {
                s.size = Some(c.new_size);
            }
            s.configured = true;
            s.ready = true;
        }
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer && self.pointer_dev.is_none() {
            self.pointer_dev = self.seat.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer_dev.take() {
                p.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[SctkPointerEvent]) {
        for e in events {
            let Some(i) = self.slot_of(&e.surface) else { continue };
            let (x, y) = e.position;
            if self.debug_pointer {
                eprintln!("pointer {:?} on {:?} at ({x:.0},{y:.0})", e.kind, self.slots[i].target.output);
            }
            let kind = match e.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => PointerKind::Move,
                PointerEventKind::Press { .. } => PointerKind::Down,
                PointerEventKind::Release { .. } => PointerKind::Up,
                _ => continue,
            };
            let p = &mut self.slots[i].surf.as_mut().unwrap().pointer;
            p.events.push(PointerEvent { kind, x, y });
            // a painter that never drains must not grow this without bound
            if p.events.len() > 512 {
                p.events.drain(..256);
            }
        }
    }
}

/// What a painter wants after a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Keep going (a frame was presented).
    Continue,
    /// End the whole run.
    Stop,
    /// Nothing was presented: drop this painter and build a new one with `make` right away (settings changed).
    Reload,
}

/// One frame: `(seconds of unpaused run time, swapchain, pointer events)`.
pub type Painter<'c> = Box<dyn FnMut(f32, &mut Swapchain<'c>, &mut Pointer) -> Result<Flow> + 'c>;

fn connect() -> Result<(Connection, GlobalList, EventQueue<App>)> {
    let conn = Connection::connect_to_env().map_err(|e| anyhow!("cannot connect to Wayland: {e}"))?;
    let (globals, queue) = registry_queue_init::<App>(&conn).map_err(|e| anyhow!("registry: {e}"))?;
    Ok((conn, globals, queue))
}

/// Names of the compositor's outputs (connector names, when the compositor reports them).
pub fn list_outputs() -> Result<Vec<String>> {
    let (_conn, globals, mut queue) = connect()?;
    let cfg = Config {
        mode: Mode::Layer { layer: LayerKind::Background },
        size: (0, 0),
        targets: vec![],
        pause: PausePolicy { enabled: false, ..Default::default() },
    };
    let mut app = App::new(&globals, &queue.handle(), &cfg)?;
    // outputs are announced asynchronously; two roundtrips populate their info
    queue.roundtrip(&mut app)?;
    queue.roundtrip(&mut app)?;
    if std::env::var_os("WE_DEBUG_GLOBALS").is_some() {
        for g in globals.contents().clone_list() {
            eprintln!("global {} v{}", g.interface, g.version);
        }
    }
    Ok(app.outputs.outputs().filter_map(|o| app.outputs.info(&o)).map(|i| i.name.unwrap_or_default()).collect())
}

/// Sleep until the Wayland socket has events (or `timeout` passes), then dispatch them.
fn wait_events(conn: &Connection, queue: &mut EventQueue<App>, app: &mut App, timeout: Option<Duration>) -> Result<()> {
    use rustix::event::{poll, PollFd, PollFlags};
    use smithay_client_toolkit::reexports::client::backend::WaylandError;
    // A full socket buffer (the compositor is busy, e.g. while it removes an output) is not an error: wait until the
    // socket is writable again instead of giving up, which would take every wallpaper down with it.
    let blocked = match conn.flush() {
        Ok(()) => false,
        Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => true,
        Err(e) => return Err(anyhow!("wayland flush: {e}")),
    };
    if let Some(guard) = queue.prepare_read() {
        let ts = timeout.map(|d| rustix::time::Timespec { tv_sec: d.as_secs() as _, tv_nsec: d.subsec_nanos() as _ });
        let readable = {
            let fd = guard.connection_fd();
            let mut fds = [PollFd::new(&fd, if blocked { PollFlags::IN | PollFlags::OUT } else { PollFlags::IN })];
            match poll(&mut fds, ts.as_ref()) {
                Ok(n) => n > 0 && fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR),
                Err(rustix::io::Errno::INTR) => false,
                Err(e) => return Err(anyhow!("poll: {e}")),
            }
        };
        if readable {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(anyhow!("wayland read: {e}")),
            }
        }
    }
    queue.dispatch_pending(app)?;
    Ok(())
}

/// Did Vulkan report that the window system surface no longer exists (its output was unplugged)?
fn is_surface_lost(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<ash::vk::Result>() == Some(&ash::vk::Result::ERROR_SURFACE_LOST_KHR))
        || format!("{e:#}").contains("ERROR_SURFACE_LOST_KHR")
}

/// Per-target render state that lives alongside its [`Surf`].
struct Live<'c> {
    // field order = drop order: the painter (renderer) goes before the swapchain
    paint: Option<Painter<'c>>,
    sc: Swapchain<'c>,
    start: Instant,
    paused_total: Duration,
    paused_at: Option<Instant>,
    next: Instant,
    interval: Duration,
}

impl Live<'_> {
    fn finish(&mut self) {
        let _ = self.sc.wait_prev();
        self.paint = None;
    }
}

/// Show wallpapers until the window is closed or a painter returns `false`. `make(target, size, span)` builds the
/// painter for target `target` once its surface is configured (and again after an unload/resume cycle or a
/// re-plug), `size` being the surface size in pixels and `span` the share of a spanned wallpaper this output shows
/// (`None` when the target is in no group, or the compositor did not tell where the outputs are). `paused(target, true/false)` reports every pause and resume
/// (also when the painter is kept).
pub fn run<'c>(
    ctx: &'c Context,
    cfg: &Config,
    mut make: impl FnMut(usize, (u32, u32), Option<Span>) -> Result<Painter<'c>>,
    mut paused: impl FnMut(usize, bool),
) -> Result<()> {
    if cfg.targets.is_empty() {
        return Err(anyhow!("no targets"));
    }
    let (conn, globals, mut queue) = connect()?;
    let qh = queue.handle();
    let mut cfg = cfg.clone();
    if matches!(cfg.mode, Mode::Window { .. }) {
        cfg.targets.truncate(1);
        cfg.pause.enabled = false;
    }
    let mut app = App::new(&globals, &qh, &cfg)?;
    queue.roundtrip(&mut app)?;
    queue.roundtrip(&mut app)?;
    let display = conn.backend().display_ptr() as *mut std::ffi::c_void;
    let mut live: Vec<Option<Live<'c>>> = (0..cfg.targets.len()).map(|_| None).collect();
    let mut result = Ok(());

    'main: while !app.exit {
        queue.dispatch_pending(&mut app)?;
        app.ensure_surfaces(&qh);
        if app.toplevels.dirty {
            app.recompute_pause();
        }
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let mut note = |t: Instant| wake = Some(wake.map_or(t, |w| w.min(t)));
        for i in 0..app.slots.len() {
            // tear down surfaces the compositor closed (output unplugged)
            if app.slots[i].surf.as_ref().is_some_and(|s| s.closed) {
                if let Some(mut l) = live[i].take() {
                    l.finish();
                    // the other outputs may all be paused, and then nothing else would release the memory
                    ctx.release_unused_memory()?;
                }
                app.slots[i].surf = None;
                app.slots[i].retry_at = Some(now + Duration::from_secs(1));
                log::info!("surface for {:?} closed", app.slots[i].target.output);
                continue;
            }
            // only a missing surface waits for its retry time; a stale one would make the loop spin
            if app.slots[i].surf.is_none() {
                if let Some(t) = app.slots[i].retry_at {
                    note(t);
                }
            }
            let fps = app.slots[i].target.fps;
            let span = app.span_of(i);
            let Some(s) = app.slots[i].surf.as_mut() else { continue };
            if !s.configured {
                continue;
            }
            let size = s.size.unwrap_or(cfg.size);
            if live[i].is_none() {
                let wl_surface = s.surface.id().as_ptr() as *mut std::ffi::c_void;
                let sc = match Swapchain::new(ctx, display, wl_surface, size) {
                    Ok(sc) => sc,
                    Err(e) if is_surface_lost(&e) => {
                        s.closed = true;
                        note(now);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let interval = Duration::from_secs_f32(1.0 / fps.max(1.0));
                live[i] = Some(Live { paint: None, sc, start: now, paused_total: Duration::ZERO, paused_at: None, next: now, interval });
            }
            let l = live[i].as_mut().unwrap();
            // pause / resume transitions
            if s.paused && l.paused_at.is_none() {
                l.paused_at = Some(now);
                if cfg.pause.unload {
                    l.finish();
                    ctx.release_unused_memory()?;
                }
                paused(i, true);
            } else if !s.paused && l.paused_at.is_some() {
                l.paused_total += now - l.paused_at.take().unwrap();
                s.ready = true;
                l.next = now;
                paused(i, false);
            }
            if s.paused {
                continue;
            }
            if l.paint.is_none() {
                l.paint = Some(make(i, (l.sc.extent.width, l.sc.extent.height), span)?);
            }
            if let Some((w, h)) = s.size {
                if (w, h) != (l.sc.extent.width, l.sc.extent.height) {
                    match l.sc.recreate((w, h)) {
                        Ok(()) => {}
                        Err(e) if is_surface_lost(&e) => {
                            s.closed = true;
                            note(now);
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            if !s.ready {
                continue;
            }
            if now < l.next {
                note(l.next);
                continue;
            }
            l.next = now.max(l.next) + l.interval;
            s.ready = false;
            s.surface.frame(&qh, FrameCallbackData(s.surface.clone()));
            let t = (now - l.start - l.paused_total).as_secs_f32();
            let keep_going = (l.paint.as_mut().unwrap())(t, &mut l.sc, &mut s.pointer);
            match keep_going {
                Ok(Flow::Continue) => {}
                Ok(Flow::Stop) => break 'main,
                Ok(Flow::Reload) => {
                    l.finish();
                    s.ready = true;
                    l.next = now;
                    note(now); // do not sleep: rebuild and paint right away
                }
                Err(e) if is_surface_lost(&e) => {
                    // the output went away before the compositor said so: treat it like a closed surface
                    s.closed = true;
                    note(now);
                }
                Err(e) => {
                    result = Err(e);
                    break 'main;
                }
            }
        }
        let timeout = wake.map(|w| w.saturating_duration_since(Instant::now()));
        wait_events(&conn, &mut queue, &mut app, timeout)?;
    }
    for l in live.iter_mut().flatten() {
        l.finish();
    }
    // swapchains must go before the surfaces they present to
    live.clear();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_surface_is_recognised_however_it_was_wrapped() {
        let direct: anyhow::Error = ash::vk::Result::ERROR_SURFACE_LOST_KHR.into();
        assert!(is_surface_lost(&direct));
        assert!(is_surface_lost(&anyhow!("present: {}", ash::vk::Result::ERROR_SURFACE_LOST_KHR)));
        assert!(!is_surface_lost(&anyhow::Error::from(ash::vk::Result::ERROR_OUT_OF_HOST_MEMORY)));
    }

    #[test]
    fn spanned_outputs_share_one_canvas() {
        // two outputs side by side, the left one taller: the canvas is their bounding box
        let left = Placed { pos: (0, 0), size: (2560, 1440), scale: 1 };
        let right = Placed { pos: (2560, 240), size: (1920, 1200), scale: 1 };
        let a = span_layout(&[left, right], 0);
        let b = span_layout(&[left, right], 1);
        assert_eq!(a, Span { canvas: (4480, 1440), offset: (0, 0) });
        assert_eq!(b, Span { canvas: (4480, 1440), offset: (2560, 240) });
        // negative positions (an output left of the origin) and scale 2: pixels of the densest member
        let x = Placed { pos: (-1000, 0), size: (1000, 500), scale: 2 };
        let y = Placed { pos: (0, 0), size: (1000, 500), scale: 1 };
        assert_eq!(span_layout(&[x, y], 0), Span { canvas: (4000, 1000), offset: (0, 0) });
        assert_eq!(span_layout(&[x, y], 1), Span { canvas: (4000, 1000), offset: (2000, 0) });
    }

    #[test]
    fn layer_names() {
        assert_eq!("bottom".parse(), Ok(LayerKind::Bottom));
        assert_eq!("overlay".parse(), Ok(LayerKind::Overlay));
        assert!("middle".parse::<LayerKind>().is_err());
        assert_eq!(LayerKind::default(), LayerKind::Bottom);
    }
}
