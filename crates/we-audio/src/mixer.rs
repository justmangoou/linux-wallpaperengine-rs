//! The mixer: sums every playing sound into one stereo stream. Pure logic, no audio device, so it can be tested.

use crate::decode::{Data, Source};
use rand::{rngs::SmallRng, RngExt, SeedableRng};
use std::collections::HashMap;

/// Output sample rate. Most Wallpaper Engine sounds are 44.1 kHz, so most need no resampling.
pub const RATE: u32 = 44_100;
/// Time to fade a sound's volume to a new value (no clicks when a property changes or auto-mute kicks in).
const RAMP: f32 = 0.05;

/// How a sound repeats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Restart as soon as the sound ends.
    Loop,
    /// Play once, wait a random time (seconds) in the range, play again.
    Random { min: f32, max: f32 },
}

/// What a script can do to a sound object (`thisScene.getLayer(name).play()` and friends).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Control {
    Play,
    /// Keep the position.
    Pause,
    /// Back to the start.
    Stop,
    Volume(f32),
}

/// One sound file of a scene object, as the mixer plays it.
#[derive(Clone)]
pub struct Spec {
    /// Unique within a wallpaper (object id + file name).
    pub key: String,
    /// Scene object id the sound belongs to (what scripts address).
    pub object: i32,
    pub data: Data,
    pub volume: f32,
    pub mode: Mode,
    /// The sound is loaded but does not play (`startsilent`).
    pub silent: bool,
}

struct Voice {
    wallpaper: String,
    spec: Spec,
    src: Option<Source>,
    /// Seconds to wait before the next play (random mode).
    wait: f32,
    /// The source was rewound after a random-mode play: prime the frame pair when the wait is over.
    restart: bool,
    cur: [f32; 2],
    next: [f32; 2],
    frac: f64,
    gain: f32,
    rng: SmallRng,
}

impl Voice {
    fn new(wallpaper: &str, spec: Spec, seed: u64) -> Option<Self> {
        let src = match Source::open_at(spec.data.clone(), RATE, spec.mode == Mode::Loop) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("sound {}: {e}", spec.key);
                return None;
            }
        };
        let mut rng = SmallRng::seed_from_u64(seed);
        let wait = match spec.mode {
            Mode::Loop => 0.0,
            Mode::Random { min, max } => random_wait(&mut rng, min, max),
        };
        let gain = spec.volume;
        let mut v = Self {
            wallpaper: wallpaper.into(),
            spec,
            src: Some(src),
            wait,
            restart: false,
            cur: [0.0; 2],
            next: [0.0; 2],
            frac: 1.0,
            gain,
            rng,
        };
        v.cur = v.pull();
        v.next = v.pull();
        v.frac = 0.0;
        Some(v)
    }

    /// Next frame of the source at its own rate, restarting a looped sound (silence while waiting / ended).
    fn pull(&mut self) -> [f32; 2] {
        let Some(src) = self.src.as_mut() else { return [0.0; 2] };
        if let Some(f) = src.next_frame() {
            return f;
        }
        match self.spec.mode {
            Mode::Loop => {
                if src.rewind().is_ok() {
                    return src.next_frame().unwrap_or([0.0; 2]);
                }
                self.src = None;
            }
            Mode::Random { min, max } => {
                self.wait = random_wait(&mut self.rng, min, max);
                if src.rewind().is_err() {
                    self.src = None;
                }
                // the rest of this chunk is silence; playing resumes once `wait` has run out
                self.restart = true;
            }
        }
        [0.0; 2]
    }
}

fn random_wait(rng: &mut SmallRng, min: f32, max: f32) -> f32 {
    let (a, b) = (min.max(0.0), max.max(min).max(0.0));
    if b > a {
        rng.random_range(a..b)
    } else {
        a
    }
}

#[derive(Default)]
pub struct Mixer {
    voices: Vec<Voice>,
    /// Number of live users per wallpaper (an output showing it). Sounds play only while somebody is watching.
    leases: HashMap<String, usize>,
    master: f32,
    master_target: f32,
    seed: u64,
}

impl Mixer {
    pub fn new(master: f32) -> Self {
        Self { master, master_target: master, ..Default::default() }
    }

    /// Replace the sounds of `wallpaper`: sounds that are still wanted keep playing (only their volume and mode are
    /// updated), new ones start, the rest are dropped.
    pub fn set_sounds(&mut self, wallpaper: &str, specs: Vec<Spec>) {
        let (mut old, others): (Vec<Voice>, Vec<Voice>) =
            std::mem::take(&mut self.voices).into_iter().partition(|v| v.wallpaper == wallpaper);
        self.voices = others;
        for spec in specs {
            if let Some(i) = old.iter().position(|v| v.spec.key == spec.key && v.spec.data.same(&spec.data)) {
                let mut v = old.swap_remove(i);
                v.spec.volume = spec.volume;
                v.spec.silent = spec.silent;
                v.spec.mode = spec.mode;
                self.voices.push(v);
            } else {
                self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                if let Some(v) = Voice::new(wallpaper, spec, self.seed) {
                    self.voices.push(v);
                }
            }
        }
    }

    /// Apply a script's command to every sound of one scene object.
    pub fn control(&mut self, wallpaper: &str, object: i32, c: Control) {
        for v in self.voices.iter_mut().filter(|v| v.wallpaper == wallpaper && v.spec.object == object) {
            match c {
                Control::Play => v.spec.silent = false,
                Control::Pause => v.spec.silent = true,
                Control::Stop => {
                    v.spec.silent = true;
                    v.wait = 0.0;
                    v.restart = true;
                    if v.src.as_mut().is_some_and(|s| s.rewind().is_err()) {
                        v.src = None;
                    }
                }
                Control::Volume(x) => v.spec.volume = x.clamp(0.0, 1.0),
            }
        }
    }

    pub fn lease(&mut self, wallpaper: &str, delta: isize) {
        let n = self.leases.entry(wallpaper.to_string()).or_insert(0);
        *n = n.saturating_add_signed(delta);
    }

    pub fn set_master(&mut self, target: f32) {
        self.master_target = target.clamp(0.0, 1.0);
    }

    fn watched(&self, v: &Voice) -> bool {
        self.leases.get(&v.wallpaper).copied().unwrap_or(0) > 0
    }

    /// True while something wants to be heard (the output stream is only open then).
    pub fn active(&self) -> bool {
        self.voices.iter().any(|v| self.watched(v) && !v.spec.silent && v.src.is_some())
    }

    /// Mix `out.len() / 2` stereo frames (interleaved) into `out`, which must be zeroed.
    pub fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let dt = frames as f32 / RATE as f32;
        let ramp = (dt / RAMP).min(1.0);
        let (m0, m1) = (self.master, self.master + (self.master_target - self.master) * ramp);
        self.master = m1;
        let leases = &self.leases;
        for v in &mut self.voices {
            let watched = leases.get(&v.wallpaper).copied().unwrap_or(0) > 0;
            if !watched || v.spec.silent || v.src.is_none() {
                continue;
            }
            if v.wait > 0.0 {
                v.wait -= dt;
                if v.wait > 0.0 {
                    continue;
                }
            }
            if v.restart {
                v.restart = false;
                v.cur = v.pull();
                v.next = v.pull();
                v.frac = 0.0;
                if v.wait > 0.0 || v.src.is_none() {
                    continue;
                }
            }
            let step = v.src.as_ref().map_or(1.0, |s| s.step(RATE));
            let g0 = v.gain;
            let g1 = g0 + (v.spec.volume - g0) * ramp;
            v.gain = g1;
            for i in 0..frames {
                if v.wait > 0.0 || v.src.is_none() {
                    break; // ended mid-chunk
                }
                let t = i as f32 / frames as f32;
                let gain = (g0 + (g1 - g0) * t) * (m0 + (m1 - m0) * t);
                let f = v.frac as f32;
                out[2 * i] += (v.cur[0] + (v.next[0] - v.cur[0]) * f) * gain;
                out[2 * i + 1] += (v.cur[1] + (v.next[1] - v.cur[1]) * f) * gain;
                v.frac += step;
                while v.frac >= 1.0 {
                    v.frac -= 1.0;
                    v.cur = v.next;
                    v.next = v.pull();
                    if v.wait > 0.0 {
                        break;
                    }
                }
            }
        }
        for s in out.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::test_wav;

    fn tone(rate: u32, n: usize, level: i16) -> Data {
        test_wav(rate, &vec![level; n]).into()
    }

    fn spec(key: &str, data: Data, volume: f32, mode: Mode) -> Spec {
        Spec { key: key.into(), object: 1, data, volume, mode, silent: false }
    }

    fn render(m: &mut Mixer, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames * 2];
        m.render(&mut out);
        out
    }

    /// Like the output thread: fixed-size chunks.
    fn render_chunks(m: &mut Mixer, frames: usize) -> Vec<f32> {
        (0..frames / 1024).flat_map(|_| render(m, 1024)).collect()
    }

    #[test]
    fn plays_only_while_a_wallpaper_is_watched() {
        let mut m = Mixer::new(1.0);
        m.set_sounds("w", vec![spec("a", tone(RATE, 44_100, 16384), 1.0, Mode::Loop)]);
        assert!(!m.active() && render(&mut m, 256).iter().all(|s| *s == 0.0));
        m.lease("w", 1);
        assert!(m.active());
        let out = render(&mut m, 256);
        assert!((out[400] - 0.5).abs() < 0.01, "{}", out[400]);
        m.lease("w", -1);
        assert!(!m.active() && render(&mut m, 256).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn volume_and_master_scale_and_fade_without_clicks() {
        let mut m = Mixer::new(0.5);
        m.set_sounds("w", vec![spec("a", tone(RATE, 44_100, 16384), 0.5, Mode::Loop)]);
        m.lease("w", 1);
        let out = render(&mut m, 512);
        assert!((out[800] - 0.125).abs() < 0.005, "{}", out[800]);
        // a volume change is a ramp, not a step
        m.set_master(0.0);
        let out = render(&mut m, 4410); // 100 ms
        let steps = out.windows(2).map(|w| (w[0] - w[1]).abs()).fold(0.0f32, f32::max);
        assert!(steps < 0.01, "{steps}");
        assert!(out.last().unwrap().abs() < 0.01);
    }

    #[test]
    fn loops_without_gaps_and_resamples() {
        let mut m = Mixer::new(1.0);
        // 100 frames at 22.05 kHz = 200 output frames per loop
        m.set_sounds("w", vec![spec("a", tone(22_050, 100, 8192), 1.0, Mode::Loop)]);
        m.lease("w", 1);
        let out = render(&mut m, 4000);
        // the filter needs a moment at the very start (the signal begins from silence); after that the loop
        // points (every 200 frames) must not show
        let worst = out.iter().step_by(2).skip(1500).map(|s| (*s - 0.25).abs()).fold(0.0, f32::max);
        assert!(worst < 0.01, "constant level across the loop points: {worst}");
    }

    #[test]
    fn random_mode_waits_between_plays() {
        let mut m = Mixer::new(1.0);
        // 0.1 s sound, then 0.5-0.5 s of silence
        m.set_sounds("w", vec![spec("a", tone(RATE, 4410, 16384), 1.0, Mode::Random { min: 0.5, max: 0.5 })]);
        m.lease("w", 1);
        let silence = render_chunks(&mut m, 20_000); // initial wait (22050 frames)
        assert!(silence.iter().all(|s| s.abs() < 1e-6));
        let played = render_chunks(&mut m, 8192);
        assert!(played.iter().any(|s| s.abs() > 0.4));
        let after = render_chunks(&mut m, 16_384);
        assert!(after.iter().all(|s| s.abs() < 1e-6), "silent again after the sound ended");
        let again = render_chunks(&mut m, 8192);
        assert!(again.iter().any(|s| s.abs() > 0.4), "and plays again");
    }

    #[test]
    fn set_sounds_keeps_matching_sounds_and_updates_volume() {
        let data = tone(RATE, 44_100, 16384);
        let mut m = Mixer::new(1.0);
        m.set_sounds("w", vec![spec("a", data.clone(), 1.0, Mode::Loop), spec("gone", data.clone(), 1.0, Mode::Loop)]);
        m.lease("w", 1);
        render(&mut m, 1024);
        m.set_sounds("w", vec![spec("a", data.clone(), 0.25, Mode::Loop)]);
        assert_eq!(m.voices.len(), 1);
        let out = render_chunks(&mut m, 8192);
        assert!((out[2 * 8000] - 0.125).abs() < 0.01, "{}", out[2 * 8000]);
        // other wallpapers are untouched
        m.set_sounds("x", vec![spec("b", data, 1.0, Mode::Loop)]);
        m.set_sounds("w", vec![]);
        assert_eq!(m.voices.len(), 1);
    }

    #[test]
    fn silent_sounds_do_not_play_and_output_is_clamped() {
        let data = tone(RATE, 44_100, 30000);
        let mut m = Mixer::new(1.0);
        let mut s = spec("a", data.clone(), 1.0, Mode::Loop);
        s.silent = true;
        m.set_sounds("w", vec![s, spec("b", data.clone(), 1.0, Mode::Loop), spec("c", data, 1.0, Mode::Loop)]);
        m.lease("w", 1);
        let out = render(&mut m, 512);
        assert!(out.iter().all(|s| s.abs() <= 1.0) && out[600] > 0.99, "two loud sounds clip at 1.0, the silent one adds nothing");
    }

    #[test]
    fn scripts_can_play_pause_stop_and_set_the_volume() {
        let mut m = Mixer::new(1.0);
        m.lease("w", 1);
        let mut s = spec("a", tone(RATE, 44_100, 16384), 1.0, Mode::Loop);
        s.silent = true; // startsilent
        m.set_sounds("w", vec![s]);
        assert!(render_chunks(&mut m, 4096).iter().all(|x| *x == 0.0));
        assert!(!m.active());
        m.control("w", 1, Control::Play);
        assert!(m.active());
        assert!(render_chunks(&mut m, 4096).iter().any(|x| *x > 0.1));
        m.control("w", 1, Control::Pause);
        assert!(render_chunks(&mut m, 4096).iter().all(|x| *x == 0.0));
        m.control("w", 1, Control::Volume(0.5));
        m.control("w", 1, Control::Play);
        let out = render_chunks(&mut m, 8192);
        assert!((out[out.len() - 1] - 0.25).abs() < 0.01, "ramped to the new volume: {}", out[out.len() - 1]);
        m.control("w", 1, Control::Stop);
        assert!(render_chunks(&mut m, 2048).iter().all(|x| *x == 0.0));
        m.control("w", 2, Control::Play); // another object: nothing happens
        assert!(!m.active());
        m.control("w", 1, Control::Play);
        assert!(render_chunks(&mut m, 2048).iter().any(|x| *x > 0.1), "plays again after stop");
    }

    #[test]
    fn undecodable_sound_is_skipped() {
        let mut m = Mixer::new(1.0);
        m.set_sounds("w", vec![spec("bad", Data::Memory(vec![0u8; 64].into()), 1.0, Mode::Loop)]);
        assert!(m.voices.is_empty());
    }
}
