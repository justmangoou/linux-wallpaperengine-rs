//! Wallpaper audio: scene sounds, the audio-reactive spectrum and auto-mute, through PulseAudio (or PipeWire's
//! pulse server). Nothing here ever fails the wallpaper: with no audio server the sounds are simply off.

mod decode;
mod mixer;
mod pulse;
mod spectrum;

pub use decode::{Data, FileRange};
pub use mixer::{Control, Mode, Spec, RATE};
pub use spectrum::{Bands, Smoother, BANDS};

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Settings for [`Audio::new`].
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// Master volume, 0..1.
    pub volume: f32,
    /// No sound output at all (the spectrum still works).
    pub silent: bool,
    /// Mute while another application plays sound.
    pub automute: bool,
    /// Analyse the system output for audio-reactive wallpapers.
    pub processing: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { volume: 15.0 / 128.0, silent: false, automute: true, processing: true }
    }
}

pub(crate) struct Shared {
    pub mixer: Mutex<mixer::Mixer>,
    /// Signalled when sounds or leases change: the output thread sleeps on it while nothing plays.
    pub wake: Condvar,
    pub stop: AtomicBool,
    pub volume: f32,
    pub automute: bool,
    pub others_playing: AtomicBool,
    pub want_spectrum: AtomicUsize,
    pub bands: Mutex<Bands>,
}

/// The audio engine of the process; cheap to clone.
#[derive(Clone)]
pub struct Audio {
    sh: Arc<Shared>,
    opts: Options,
    /// Threads are started on first use: a wallpaper without sounds or audio effects costs nothing.
    started: Arc<[std::sync::Once; 2]>,
    /// Dropped with the last clone: stops the threads.
    _stop: Arc<StopOnDrop>,
}

struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        // the capture thread notices after its current read
        self.0.stop.store(true, Ordering::Relaxed);
    }
}

impl Audio {
    /// Create the engine. The output and capture threads only start once a wallpaper needs them.
    pub fn new(opts: Options) -> Self {
        let volume = opts.volume.clamp(0.0, 1.0);
        let sh = Arc::new(Shared {
            mixer: Mutex::new(mixer::Mixer::new(volume)),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            volume,
            automute: opts.automute,
            others_playing: AtomicBool::new(false),
            want_spectrum: AtomicUsize::new(0),
            bands: Mutex::new(Bands::default()),
        });
        Self { _stop: Arc::new(StopOnDrop(sh.clone())), sh, opts, started: Arc::new([std::sync::Once::new(), std::sync::Once::new()]) }
    }

    fn spawn(&self, name: &str, f: fn(Arc<Shared>)) {
        let sh = self.sh.clone();
        if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(move || f(sh)) {
            log::warn!("cannot start the {name} thread: {e}");
        }
    }

    /// Replace the sounds of one wallpaper. Sounds already playing keep their position (only the volume and mode are
    /// updated), so a property change does not restart the music.
    pub fn set_sounds(&self, wallpaper: &str, sounds: Vec<Spec>) {
        if !sounds.is_empty() && !self.opts.silent {
            self.started[0].call_once(|| {
                self.spawn("audio-out", pulse::playback);
                if self.opts.automute {
                    self.spawn("audio-detect", pulse::detect_playing);
                }
            });
        }
        self.sh.mixer.lock().unwrap().set_sounds(wallpaper, sounds);
        self.sh.wake.notify_all();
    }

    /// A script's command for the sound object `object` of `wallpaper` (play, pause, stop, volume).
    pub fn control(&self, wallpaper: &str, object: i32, c: Control) {
        self.sh.mixer.lock().unwrap().control(wallpaper, object, c);
        self.sh.wake.notify_all();
    }

    /// Sounds of `wallpaper` play while at least one lease is alive (an output is showing it and not paused).
    pub fn lease(&self, wallpaper: &str) -> Lease {
        self.sh.mixer.lock().unwrap().lease(wallpaper, 1);
        self.sh.wake.notify_all();
        Lease { sh: self.sh.clone(), wallpaper: wallpaper.to_string() }
    }

    /// Is another application playing sound right now (what auto-mute reacts to)? Only tracked while sounds play.
    pub fn others_playing(&self) -> bool {
        self.sh.others_playing.load(Ordering::Relaxed)
    }

    /// Start analysing the output until the returned reader is dropped. Without `--no-audio-processing` only.
    pub fn spectrum(&self) -> Option<SpectrumReader> {
        if !self.opts.processing {
            return None;
        }
        self.started[1].call_once(|| self.spawn("audio-capture", pulse::capture));
        self.sh.want_spectrum.fetch_add(1, Ordering::Relaxed);
        Some(SpectrumReader { sh: self.sh.clone(), smoother: Smoother::default() })
    }
}

/// Held while an output shows a wallpaper: its sounds play as long as one lease for it is alive, and stop when the last
/// is dropped.
pub struct Lease {
    sh: Arc<Shared>,
    wallpaper: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.sh.mixer.lock().unwrap().lease(&self.wallpaper, -1);
        self.sh.wake.notify_all();
    }
}

/// Reads the audio spectrum for the renderer, smoothed over time. The capture thread runs while a reader exists.
pub struct SpectrumReader {
    sh: Arc<Shared>,
    smoother: Smoother,
}

impl SpectrumReader {
    /// Current bands, smoothed over the `dt` seconds since the last call.
    pub fn bands(&mut self, dt: f32) -> &Bands {
        let target = *self.sh.bands.lock().unwrap();
        self.smoother.update(&target, dt)
    }
}

impl Drop for SpectrumReader {
    fn drop(&mut self) {
        self.sh.want_spectrum.fetch_sub(1, Ordering::Relaxed);
    }
}
