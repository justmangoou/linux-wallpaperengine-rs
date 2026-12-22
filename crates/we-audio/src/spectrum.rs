//! Audio-reactive data: a 64-band spectrum per channel from the system output, in the shape the wallpapers expect
//! (`g_AudioSpectrum16/32/64Left/Right`, `engine.registerAudioBuffers`).

use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Samples per analysis window.
pub const WINDOW: usize = 1024;
pub const BANDS: usize = 64;

/// Per-channel band levels, 0..1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bands {
    pub left: [f32; BANDS],
    pub right: [f32; BANDS],
}

impl Default for Bands {
    fn default() -> Self {
        Self { left: [0.0; BANDS], right: [0.0; BANDS] }
    }
}

impl Bands {
    /// The channel reduced to `n` bands (16, 32 or 64) by averaging neighbours.
    pub fn resample(channel: &[f32; BANDS], n: usize) -> Vec<f32> {
        let n = n.clamp(1, BANDS);
        let group = BANDS / n;
        (0..n).map(|i| channel[i * group..(i + 1) * group].iter().sum::<f32>() / group as f32).collect()
    }

    /// Mean of the left and right channel.
    pub fn average(&self) -> [f32; BANDS] {
        std::array::from_fn(|i| (self.left[i] + self.right[i]) * 0.5)
    }
}

/// Windowed FFT of one channel into 64 bands.
pub struct Analyzer {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyzer {
    pub fn new() -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
        // Hann, scaled by 2 so a full-scale tone reads like it would unwindowed
        let window = (0..WINDOW).map(|i| (1.0 - (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos()) * 0.5 * 2.0).collect();
        Self { input: fft.make_input_vec(), output: fft.make_output_vec(), scratch: fft.make_scratch_vec(), fft, window }
    }

    /// `samples` is `WINDOW` mono samples in -1..1. The bands are the low 128 bins (up to ~5.5 kHz at 44.1 kHz, as
    /// upstream), log-scaled: `0.35 * log10(power)`, tilted so the highs are not drowned by the bass.
    pub fn bands(&mut self, samples: &[f32]) -> [f32; BANDS] {
        for ((o, s), w) in self.input.iter_mut().zip(samples).zip(&self.window) {
            *o = s * w;
        }
        let mut out = [0.0; BANDS];
        if self.fft.process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch).is_err() {
            return out;
        }
        for (band, o) in out.iter_mut().enumerate() {
            let power = (self.output[band * 2].norm_sqr() + self.output[band * 2 + 1].norm_sqr()) * 0.5;
            let level = if power > 0.0 { 0.35 * power.log10() } else { 0.0 };
            let tilt = 2.0 - ((1.0 - band as f32 / (BANDS - 1) as f32) - 0.5).exp();
            *o = (level * tilt).clamp(0.0, 1.0);
        }
        out
    }
}

/// Reader side: follows the analysed target with a bounded speed, so bars do not flicker at a low frame rate.
#[derive(Default)]
pub struct Smoother {
    pub current: Bands,
}

impl Smoother {
    /// Full range per second (upstream moves 0.3 per frame, i.e. frame-rate dependent).
    const SPEED: f32 = 18.0;

    /// Move the smoothed bands towards `target`, at a fixed speed per second (`dt` is capped at 0.2 s).
    pub fn update(&mut self, target: &Bands, dt: f32) -> &Bands {
        let step = Self::SPEED * dt.clamp(0.0, 0.2);
        for (c, t) in self.current.left.iter_mut().zip(&target.left).chain(self.current.right.iter_mut().zip(&target.right)) {
            *c += (*t - *c).clamp(-step, step);
        }
        &self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32) -> Vec<f32> {
        (0..WINDOW).map(|i| amp * (std::f32::consts::TAU * freq * i as f32 / 44_100.0).sin()).collect()
    }

    #[test]
    fn silence_is_zero_and_a_tone_lights_its_band() {
        let mut a = Analyzer::new();
        assert!(a.bands(&vec![0.0; WINDOW]).iter().all(|b| *b == 0.0));
        // bin spacing is 43 Hz and a band spans two bins: 1 kHz is bin ~23 -> band 11
        let b = a.bands(&sine(1000.0, 0.5));
        let peak = b.iter().enumerate().max_by(|x, y| x.1.total_cmp(y.1)).unwrap().0;
        assert!((10..=12).contains(&peak), "{peak}");
        assert!(b[peak] > 0.5 && b[50] < b[peak] * 0.5, "{b:?}");
        // a quiet tone reads lower than a loud one
        assert!(a.bands(&sine(1000.0, 0.01))[peak] < b[peak]);
    }

    #[test]
    fn resampling_averages_neighbours() {
        let mut ch = [0.0; BANDS];
        ch[0] = 1.0;
        ch[1] = 0.0;
        assert_eq!(Bands::resample(&ch, 64)[0], 1.0);
        assert_eq!(Bands::resample(&ch, 32)[0], 0.5);
        assert_eq!(Bands::resample(&ch, 16)[0], 0.25);
        assert_eq!(Bands::resample(&ch, 16).len(), 16);
    }

    #[test]
    fn smoother_moves_at_a_bounded_speed() {
        let mut s = Smoother::default();
        let mut target = Bands::default();
        target.left[3] = 1.0;
        s.update(&target, 1.0 / 60.0);
        assert!((s.current.left[3] - 0.3).abs() < 1e-4, "{}", s.current.left[3]);
        for _ in 0..10 {
            s.update(&target, 1.0 / 60.0);
        }
        assert_eq!(s.current.left[3], 1.0);
        s.update(&Bands::default(), 1.0 / 60.0);
        assert!(s.current.left[3] < 1.0 && s.current.right[3] == 0.0);
    }
}
