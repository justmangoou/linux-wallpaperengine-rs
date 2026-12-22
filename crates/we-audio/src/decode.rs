//! Streaming decoder: compressed bytes in, stereo `f32` frames out (symphonia; mp3, ogg/vorbis, wav, flac, aac).
//!
//! Sounds are decoded as they play, never all at once: a ten-minute rain loop would be hundreds of megabytes of PCM.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

/// Where the bytes of a sound come from.
#[derive(Clone)]
pub enum Data {
    /// Held in memory (generated or small files).
    Memory(Arc<[u8]>),
    /// A byte range of a file on disk (an entry of a `.pkg`, or a whole file), read while the sound plays so that
    /// long ambience loops do not occupy memory.
    File(Arc<FileRange>),
}

/// A byte range of an open file, read on demand so long sounds stay out of memory.
pub struct FileRange {
    file: File,
    offset: u64,
    len: u64,
}

impl FileRange {
    pub fn new(file: File, offset: u64, len: u64) -> Arc<Self> {
        Arc::new(Self { file, offset, len })
    }
}

impl Data {
    /// The same bytes (identity, not content): a sound whose data is unchanged keeps playing across a reload.
    pub fn same(&self, other: &Data) -> bool {
        match (self, other) {
            (Data::Memory(a), Data::Memory(b)) => Arc::ptr_eq(a, b),
            (Data::File(a), Data::File(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    fn reader(&self) -> Box<dyn MediaSource> {
        match self {
            Data::Memory(b) => Box::new(Cursor::new(b.clone())),
            Data::File(f) => Box::new(RangeReader { range: f.clone(), pos: 0 }),
        }
    }
}

impl From<Arc<[u8]>> for Data {
    fn from(b: Arc<[u8]>) -> Self {
        Data::Memory(b)
    }
}

struct RangeReader {
    range: Arc<FileRange>,
    pos: u64,
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.range.len.saturating_sub(self.pos) as usize;
        let n = buf.len().min(left);
        if n == 0 {
            return Ok(0);
        }
        let got = self.range.file.read_at(&mut buf[..n], self.range.offset + self.pos)?;
        self.pos += got as u64;
        Ok(got)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => p as i128,
            SeekFrom::End(d) => self.range.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if target < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before the start"));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

impl MediaSource for RangeReader {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.range.len)
    }
}

/// Frames per resampler call (the FFT resampler works in chunks).
const CHUNK: usize = 1024;

/// Converts the decoded frames to the output rate (FFT based, as rubato recommends for a fixed ratio).
struct Resampling {
    rs: Fft<f32>,
    ratio: f64,
    /// Interleaved stereo.
    input: Vec<f32>,
    output: Vec<f32>,
    /// Resampled frames of the last call still to hand out: `pos..len`.
    pos: usize,
    len: usize,
    /// Output frames to drop (the filter delay) before the first real one.
    skip: usize,
    /// The input is over and the filter is being flushed with silence.
    eof: bool,
    done: bool,
    in_total: u64,
    out_total: u64,
}

impl Resampling {
    fn new(from: u32, to: u32) -> Result<Self, String> {
        let rs = Fft::<f32>::new(from as usize, to as usize, CHUNK, 2, FixedSync::Input).map_err(|e| format!("resampler: {e}"))?;
        Ok(Self {
            ratio: to as f64 / from as f64,
            input: vec![0.0; rs.input_frames_max() * 2],
            output: vec![0.0; rs.output_frames_max() * 2],
            skip: rs.output_delay(),
            rs,
            pos: 0,
            len: 0,
            eof: false,
            done: false,
            in_total: 0,
            out_total: 0,
        })
    }

    fn reset(&mut self) {
        self.rs.reset();
        self.skip = self.rs.output_delay();
        (self.pos, self.len, self.eof, self.done, self.in_total, self.out_total) = (0, 0, false, false, 0, 0);
    }
}

pub struct Source {
    data: Data,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    /// Sample rate of the file.
    pub rate: u32,
    /// The decoded packet, interleaved as the file's channels are (kept to reuse its memory).
    samples: Vec<f32>,
    frames: Vec<[f32; 2]>,
    pos: usize,
    /// Set when the frames are handed out at another rate than the file's.
    resampler: Option<Resampling>,
    /// Start over at the end instead of ending, so the resampler sees the loop as one continuous signal.
    looping: bool,
}

impl Source {
    /// A source that hands out the file's frames at the file's own rate.
    pub fn open(data: Data) -> Result<Self, String> {
        let stream = MediaSourceStream::new(data.reader(), Default::default());
        let format = symphonia::default::get_probe()
            .probe(&Hint::new(), stream, FormatOptions::default(), MetadataOptions::default())
            .map_err(|e| format!("unrecognised audio: {e}"))?;
        let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
        let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("unknown audio codec")?;
        let (id, rate) = (track.id, params.sample_rate.ok_or("unknown sample rate")?);
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|e| format!("unsupported codec: {e}"))?;
        Ok(Self { data, format, decoder, track: id, rate, samples: vec![], frames: vec![], pos: 0, resampler: None, looping: false })
    }

    /// A source whose frames come out at `rate` (resampled when the file's rate differs). With `looping` it never
    /// ends: the end of the file is joined to its start before resampling, so the loop point is seamless.
    pub fn open_at(data: Data, rate: u32, looping: bool) -> Result<Self, String> {
        let mut s = Self::open(data)?;
        if s.rate != rate {
            s.resampler = Some(Resampling::new(s.rate, rate)?);
        }
        s.looping = looping;
        Ok(s)
    }

    /// How many source frames one output frame advances when the source is read with linear interpolation (1 when
    /// the frames are already at the output rate).
    pub fn step(&self, out_rate: u32) -> f64 {
        if self.resampler.is_some() {
            1.0
        } else {
            self.rate as f64 / out_rate as f64
        }
    }

    /// Back to the first frame (a new decoder; seeking is not reliable for every container).
    pub fn rewind(&mut self) -> Result<(), String> {
        self.reopen()?;
        if let Some(r) = self.resampler.as_mut() {
            r.reset();
        }
        Ok(())
    }

    /// A fresh decoder at the start of the data.
    fn reopen(&mut self) -> Result<(), String> {
        let fresh = Self::open(self.data.clone())?;
        (self.format, self.decoder, self.track, self.frames, self.pos) = (fresh.format, fresh.decoder, fresh.track, vec![], 0);
        Ok(())
    }

    /// Next stereo frame, `None` at the end of the stream.
    pub fn next_frame(&mut self) -> Option<[f32; 2]> {
        loop {
            let Some(r) = self.resampler.as_mut() else { return self.decoded_frame() };
            if r.pos < r.len {
                let f = [r.output[2 * r.pos], r.output[2 * r.pos + 1]];
                r.pos += 1;
                return Some(f);
            }
            if r.done {
                return None;
            }
            self.resample_chunk();
        }
    }

    /// The next frame as decoded, at the file's rate.
    fn decoded_frame(&mut self) -> Option<[f32; 2]> {
        while self.pos >= self.frames.len() {
            self.refill()?;
        }
        let f = self.frames[self.pos];
        self.pos += 1;
        Some(f)
    }

    /// Feed the resampler one chunk of input and keep what comes out.
    fn resample_chunk(&mut self) {
        let Some(mut r) = self.resampler.take() else { return };
        let need = r.rs.input_frames_next();
        let mut got = 0;
        while got < need && !r.eof {
            match self.decoded_frame() {
                Some(f) => {
                    r.input[2 * got] = f[0];
                    r.input[2 * got + 1] = f[1];
                    got += 1;
                }
                // the first frame of a looped sound is the one after the last
                None if self.looping && (got > 0 || r.in_total > 0) && self.reopen().is_ok() => {}
                None => r.eof = true,
            }
        }
        r.in_total += got as u64;
        let indexing = Indexing { partial_len: (got < need).then_some(got), ..Default::default() };
        let result = (|| {
            let input = InterleavedSlice::new(&r.input[..], 2, r.input.len() / 2).ok()?;
            let frames = r.output.len() / 2;
            let mut output = InterleavedSlice::new_mut(&mut r.output[..], 2, frames).ok()?;
            r.rs.process_into_buffer(&input, &mut output, Some(&indexing)).ok().map(|(_, out)| out)
        })();
        match result {
            None => r.done = true,
            Some(out) => {
                let skipped = r.skip.min(out);
                r.skip -= skipped;
                // the output of the call is `skipped..out`; move it to the front
                r.output.copy_within(2 * skipped..2 * out, 0);
                r.pos = 0;
                r.len = out - skipped;
                if r.eof {
                    // the whole signal is out once it is as long as the input was (after the rate change)
                    let expected = (r.in_total as f64 * r.ratio).ceil() as u64;
                    let room = expected.saturating_sub(r.out_total) as usize;
                    r.len = r.len.min(room);
                    if r.len == 0 {
                        r.done = true;
                    }
                }
                r.out_total += r.len as u64;
            }
        }
        self.resampler = Some(r);
    }

    /// Decode the next packet; `None` when the stream is over (or broken beyond repair).
    fn refill(&mut self) -> Option<()> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) | Err(_) => return None,
            };
            if packet.track_id != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let channels = decoded.spec().channels().count().max(1);
                    decoded.copy_to_vec_interleaved(&mut self.samples);
                    self.frames.clear();
                    self.pos = 0;
                    self.frames.extend(self.samples.chunks_exact(channels).map(|c| [c[0], if channels > 1 { c[1] } else { c[0] }]));
                    if !self.frames.is_empty() {
                        return Some(());
                    }
                }
                // a damaged packet: skip it
                Err(Error::DecodeError(_)) => continue,
                Err(_) => return None,
            }
        }
    }
}

/// A mono 16-bit PCM wav file in memory (tests).
#[cfg(test)]
pub fn test_wav(rate: u32, samples: &[i16]) -> Arc<[u8]> {
    let mut v = Vec::new();
    let data_len = (samples.len() * 2) as u32;
    v.extend(b"RIFF");
    v.extend((36 + data_len).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes()); // pcm
    v.extend(1u16.to_le_bytes()); // mono
    v.extend(rate.to_le_bytes());
    v.extend((rate * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data_len.to_le_bytes());
    for s in samples {
        v.extend(s.to_le_bytes());
    }
    v.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_wav_to_stereo_frames_and_rewinds() {
        let wav = test_wav(8000, &[0, 16384, -16384, 32767]);
        let mut s = Source::open(wav.into()).unwrap();
        assert_eq!(s.rate, 8000);
        let got: Vec<[f32; 2]> = std::iter::from_fn(|| s.next_frame()).collect();
        assert_eq!(got.len(), 4);
        assert!((got[1][0] - 0.5).abs() < 1e-3 && got[1][0] == got[1][1], "mono is duplicated to both channels");
        assert!(s.next_frame().is_none());
        s.rewind().unwrap();
        assert_eq!(s.next_frame().unwrap(), [0.0, 0.0]);
    }

    fn sine(rate: u32, hz: f32, frames: usize) -> Data {
        let v: Vec<i16> = (0..frames).map(|i| ((i as f32 / rate as f32 * hz * std::f32::consts::TAU).sin() * 16384.0) as i16).collect();
        test_wav(rate, &v).into()
    }

    fn rising_crossings(v: &[[f32; 2]]) -> usize {
        v.windows(2).filter(|w| w[0][0] < 0.0 && w[1][0] >= 0.0).count()
    }

    #[test]
    fn resampling_keeps_length_pitch_and_level() {
        // one second of 1 kHz at 24 kHz
        let mut s = Source::open_at(sine(24_000, 1000.0, 24_000), 44_100, false).unwrap();
        let out: Vec<[f32; 2]> = std::iter::from_fn(|| s.next_frame()).collect();
        assert_eq!(out.len(), 44_100);
        assert!((rising_crossings(&out) as i32 - 1000).abs() <= 2, "{}", rising_crossings(&out));
        let peak = out[2000..40_000].iter().map(|f| f[0].abs()).fold(0.0, f32::max);
        assert!((peak - 0.5).abs() < 0.02, "{peak}");
        // aligned with the input: the first sample of a sine starts at zero
        assert!(out[0][0].abs() < 0.05, "{}", out[0][0]);
        // a rewind starts the same signal again
        s.rewind().unwrap();
        let again: Vec<[f32; 2]> = std::iter::from_fn(|| s.next_frame()).collect();
        assert_eq!(again, out);
    }

    #[test]
    fn a_looping_source_joins_its_end_to_its_start() {
        // 100 whole periods of 240 Hz in 10 000 frames at 24 kHz: the loop point is invisible in the input
        let mut s = Source::open_at(sine(24_000, 240.0, 2400), 44_100, true).unwrap();
        let n = 3 * 4410 + 123;
        let out: Vec<[f32; 2]> = (0..n).map(|_| s.next_frame().unwrap()).collect();
        // the 10 periods of the file are 4410 output frames: the loops repeat sample for sample
        for i in 1000..2000 {
            assert!((out[i][0] - out[i + 4410][0]).abs() < 2e-3, "{i}: {} vs {}", out[i][0], out[i + 4410][0]);
        }
    }

    #[test]
    fn no_resampling_at_the_output_rate() {
        let s = Source::open_at(sine(44_100, 100.0, 100), 44_100, false).unwrap();
        assert!(s.resampler.is_none() && s.step(44_100) == 1.0);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Source::open(Data::Memory(vec![1u8, 2, 3, 4, 5, 6, 7, 8].into())).is_err());
    }

    /// A sound inside a bigger file (a `.pkg` entry) decodes from its byte range, without being read into memory.
    #[test]
    fn decodes_from_a_range_of_a_file() {
        let wav = test_wav(8000, &[0, 16384, -16384, 32767]);
        let path = std::env::temp_dir().join(format!("we-audio-range-{}.bin", std::process::id()));
        let mut bytes = vec![0xAB; 100];
        bytes.extend_from_slice(&wav);
        bytes.extend_from_slice(&[0xCD; 50]);
        std::fs::write(&path, &bytes).unwrap();
        let data = Data::File(FileRange::new(File::open(&path).unwrap(), 100, wav.len() as u64));
        std::fs::remove_file(&path).unwrap();
        let mut s = Source::open(data.clone()).unwrap();
        let got: Vec<[f32; 2]> = std::iter::from_fn(|| s.next_frame()).collect();
        assert_eq!(got.len(), 4);
        s.rewind().unwrap();
        assert_eq!(s.next_frame().unwrap(), [0.0, 0.0]);
        assert!(data.same(&data.clone()) && !data.same(&Data::Memory(wav)));
    }

    /// A video wallpaper's file (picture and sound in one mp4) decodes its audio track (skipped without ffmpeg).
    #[test]
    fn decodes_the_audio_of_an_mp4_with_a_video_track() {
        let path = std::env::temp_dir().join(format!("we-audio-mp4-{}.mp4", std::process::id()));
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x36:r=25:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
            ])
            .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest", "-y"])
            .arg(&path)
            .status();
        if !made.is_ok_and(|s| s.success()) {
            return;
        }
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let mut s = Source::open(Data::Memory(bytes.into())).unwrap();
        let frames: Vec<[f32; 2]> = std::iter::from_fn(|| s.next_frame()).collect();
        assert!(frames.len() > s.rate as usize / 2, "about a second of sound, got {} frames", frames.len());
        assert!(frames.iter().any(|f| f[0].abs() > 0.1), "not silence");
    }
}
