//! The PulseAudio side (also PipeWire through `pipewire-pulse`): playback, capture of the output monitor and detection
//! of other applications playing. Every loop runs on its own thread and survives a missing or restarting server.

use crate::mixer::RATE;
use crate::spectrum::{Analyzer, Bands, WINDOW};
use crate::Shared;
use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::proplist::{properties, Proplist};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_binding::volume::Volume;
use libpulse_simple_binding::Simple;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHUNK: usize = 1024; // frames per write: 23 ms
const APP: &str = "linux-wallpaperengine-rs";

fn spec() -> Spec {
    Spec { format: Format::F32le, channels: 2, rate: RATE }
}

fn log_once(flag: &mut bool, msg: impl FnOnce() -> String) {
    if !*flag {
        log::warn!("{}", msg());
        *flag = true;
    }
}

/// Mix and play. The stream is open only while a sound wants to be heard: an idle wallpaper keeps no stream (and no
/// wake-ups) alive.
pub(crate) fn playback(sh: Arc<Shared>) {
    let bytes_per_chunk = (CHUNK * 8) as u32;
    let attr =
        BufferAttr { maxlength: u32::MAX, tlength: bytes_per_chunk * 3, prebuf: bytes_per_chunk, minreq: u32::MAX, fragsize: u32::MAX };
    let mut stream: Option<Simple> = None;
    let mut idle_since = Instant::now();
    let mut warned = false;
    let mut pcm = vec![0.0f32; CHUNK * 2];
    let mut raw = vec![0u8; CHUNK * 8];
    while !sh.stop.load(Ordering::Relaxed) {
        let active = {
            let mut m = sh.mixer.lock().unwrap();
            let muted = sh.automute && sh.others_playing.load(Ordering::Relaxed);
            m.set_master(if muted { 0.0 } else { sh.volume });
            if m.active() {
                true
            } else {
                // nothing to play: sleep until sounds or leases change (a short nap while the stream is still open)
                let nap = if stream.is_some() { Duration::from_millis(250) } else { Duration::from_secs(5) };
                drop(sh.wake.wait_timeout(m, nap).unwrap());
                false
            }
        };
        if !active {
            if stream.is_some() && idle_since.elapsed() > Duration::from_secs(2) {
                stream = None; // closes the stream on the server
            }
            continue;
        }
        idle_since = Instant::now();
        if stream.is_none() {
            match Simple::new(None, APP, Direction::Playback, None, "wallpaper sounds", &spec(), None, Some(&attr)) {
                Ok(s) => stream = Some(s),
                Err(e) => {
                    log_once(&mut warned, || format!("cannot open the audio output, sounds are off until it is back: {e}"));
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
            warned = false;
        }
        pcm.fill(0.0);
        sh.mixer.lock().unwrap().render(&mut pcm);
        for (s, b) in pcm.iter().zip(raw.as_chunks_mut::<4>().0.iter_mut()) {
            *b = s.to_le_bytes();
        }
        if let Some(s) = &stream {
            if let Err(e) = s.write(&raw) {
                log::warn!("audio output lost: {e}");
                stream = None;
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// Analyse what the default output plays (its monitor source) while somebody wants the spectrum.
pub(crate) fn capture(sh: Arc<Shared>) {
    let attr = BufferAttr { maxlength: u32::MAX, tlength: u32::MAX, prebuf: u32::MAX, minreq: u32::MAX, fragsize: (WINDOW * 8) as u32 };
    let mut stream: Option<Simple> = None;
    let mut analyzer = Analyzer::new();
    let mut warned = false;
    let mut raw = vec![0u8; WINDOW * 8];
    // debug aid: record another source than the default output's monitor
    let device = std::env::var("WE_AUDIO_MONITOR").unwrap_or_else(|_| "@DEFAULT_MONITOR@".into());
    let (mut l, mut r) = (vec![0.0f32; WINDOW], vec![0.0f32; WINDOW]);
    // `@DEFAULT_MONITOR@` is resolved when the stream opens: watch the default output and reconnect when it changes
    let follow = std::env::var_os("WE_AUDIO_MONITOR").is_none();
    let (mut server, mut sink, mut checked) = (None::<Server>, String::new(), Instant::now());
    while !sh.stop.load(Ordering::Relaxed) {
        if sh.want_spectrum.load(Ordering::Relaxed) == 0 {
            stream = None;
            server = None;
            *sh.bands.lock().unwrap() = Bands::default();
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        if stream.is_none() {
            match Simple::new(None, APP, Direction::Record, Some(&device), "output monitor", &spec(), None, Some(&attr)) {
                Ok(s) => stream = Some(s),
                Err(e) => {
                    log_once(&mut warned, || format!("cannot record the audio output, audio-reactive effects stay flat: {e}"));
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
            }
            warned = false;
            sink = server_sink(&mut server).unwrap_or_default();
            checked = Instant::now();
        }
        if follow && checked.elapsed() > Duration::from_secs(2) {
            checked = Instant::now();
            if let Some(now) = server_sink(&mut server) {
                if now != sink {
                    log::info!("default audio output changed to {now}, following it");
                    stream = None;
                    continue;
                }
            }
        }
        let Some(s) = &stream else { continue };
        if let Err(e) = s.read(&mut raw) {
            log::warn!("audio capture lost: {e}");
            stream = None;
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        for (i, f) in raw.as_chunks::<8>().0.iter().enumerate() {
            l[i] = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
            r[i] = f32::from_le_bytes([f[4], f[5], f[6], f[7]]);
        }
        let bands = Bands { left: analyzer.bands(&l), right: analyzer.bands(&r) };
        *sh.bands.lock().unwrap() = bands;
    }
}

/// Name of the default output through a lazily opened (and reopened after errors) control connection.
fn server_sink(server: &mut Option<Server>) -> Option<String> {
    if server.is_none() {
        *server = Server::connect("wallpaper output watcher").ok();
    }
    match server.as_mut()?.default_sink() {
        Ok(n) => Some(n),
        Err(_) => {
            *server = None;
            None
        }
    }
}

/// Is another application playing sound? (for auto-mute) Polled twice a second.
pub(crate) fn detect_playing(sh: Arc<Shared>) {
    let mut warned = false;
    while !sh.stop.load(Ordering::Relaxed) {
        match poll_forever(&sh) {
            Ok(()) => return,
            Err(e) => {
                sh.others_playing.store(false, Ordering::Relaxed);
                log_once(&mut warned, || format!("cannot reach the audio server, auto-mute is off until it is back: {e}"));
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// A short-lived control connection to the server (queries only).
struct Server {
    // the context must drop before the mainloop it was created on
    ctx: Context,
    mainloop: Mainloop,
}

impl Server {
    fn connect(name: &str) -> Result<Self, String> {
        let mut mainloop = Mainloop::new().ok_or("no mainloop")?;
        let mut props = Proplist::new().ok_or("no proplist")?;
        props.set_str(properties::APPLICATION_NAME, APP).map_err(|_| "proplist")?;
        let mut ctx = Context::new_with_proplist(&mainloop, name, &props).ok_or("no context")?;
        ctx.connect(None, FlagSet::NOFLAGS, None).map_err(|e| format!("{e:?}"))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while ctx.get_state() != State::Ready {
            spin(&mut mainloop)?;
            if matches!(ctx.get_state(), State::Failed | State::Terminated) || Instant::now() > deadline {
                return Err("connection failed".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(Self { mainloop, ctx })
    }

    /// Run the mainloop until `done` is set (an answer of the server) or the server stops answering.
    fn wait(&mut self, done: &Cell<bool>) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_millis(500);
        while !done.get() {
            spin(&mut self.mainloop)?;
            if Instant::now() > deadline {
                return Err("the server stopped answering".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.ctx.get_state() != State::Ready {
            return Err("connection lost".into());
        }
        Ok(())
    }

    fn default_sink(&mut self) -> Result<String, String> {
        let name = Rc::new(std::cell::RefCell::new(String::new()));
        let done = Rc::new(Cell::new(false));
        let (n, d) = (name.clone(), done.clone());
        let _op = self.ctx.introspect().get_server_info(move |i| {
            *n.borrow_mut() = i.default_sink_name.as_deref().unwrap_or_default().to_string();
            d.set(true);
        });
        self.wait(&done)?;
        let name = name.borrow().clone();
        Ok(name)
    }
}

fn spin(mainloop: &mut Mainloop) -> Result<(), String> {
    match mainloop.iterate(false) {
        IterateResult::Success(_) => Ok(()),
        IterateResult::Quit(_) => Err("mainloop quit".into()),
        IterateResult::Err(e) => Err(format!("{e:?}")),
    }
}

fn poll_forever(sh: &Shared) -> Result<(), String> {
    let mut server = Server::connect("wallpaper detector")?;
    let own = std::process::id().to_string();
    while !sh.stop.load(Ordering::Relaxed) {
        let found = Rc::new(Cell::new(false));
        let done = Rc::new(Cell::new(false));
        let (f, d, own) = (found.clone(), done.clone(), own.clone());
        let _op = server.ctx.introspect().get_sink_input_info_list(move |r| match r {
            ListResult::Item(i) => {
                let theirs = i.proplist.get_str(properties::APPLICATION_PROCESS_ID).is_some_and(|p| p != own);
                if theirs && !i.corked && !i.mute && i.volume.avg() != Volume::MUTED {
                    f.set(true);
                }
            }
            _ => d.set(true),
        });
        server.wait(&done)?;
        sh.others_playing.store(found.get(), Ordering::Relaxed);
        // sounds that are not being heard need no detection: look rarely
        let idle = !sh.mixer.lock().unwrap().active();
        std::thread::sleep(Duration::from_millis(if idle { 3000 } else { 500 }));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a running server (skipped without one): the default output has a name.
    #[test]
    fn reads_the_default_output() {
        let mut server = None;
        match server_sink(&mut server) {
            Some(name) => assert!(!name.is_empty()),
            None => eprintln!("no audio server, skipped"),
        }
    }
}
