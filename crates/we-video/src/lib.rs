//! Video wallpapers: `ffmpeg` decodes (optionally with hardware acceleration), scales and loops the file and writes raw
//! RGBA frames to a pipe; a thread keeps the newest one for the renderer. Going through the command line tool keeps the
//! build free of FFmpeg's development headers, and decoding happens in a separate process.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// What `ffprobe` reports about the first video stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
}

/// Parse `ffprobe -show_entries stream=width,height,r_frame_rate -of csv=p=0` output, e.g. `3840,2160,30000/1001`.
fn parse_probe(out: &str) -> Option<Info> {
    let mut f = out.lines().next()?.trim().split(',');
    let width: u32 = f.next()?.parse().ok()?;
    let height: u32 = f.next()?.parse().ok()?;
    let rate = f.next().unwrap_or("0/1");
    let fps = match rate.split_once('/') {
        Some((n, d)) => n.parse::<f32>().ok()? / d.parse::<f32>().ok().filter(|d| *d > 0.0).unwrap_or(1.0),
        None => rate.parse().ok()?,
    };
    (width > 0 && height > 0).then_some(Info { width, height, fps: if fps.is_finite() && fps > 0.0 { fps } else { 30.0 } })
}

/// Size and frame rate of the video in `path`.
pub fn probe(path: &Path) -> Result<Info, String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height,r_frame_rate", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .map_err(|e| format!("video wallpapers need ffprobe/ffmpeg in PATH: {e}"))?;
    if !out.status.success() {
        return Err(format!("ffprobe {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim()));
    }
    parse_probe(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| format!("{}: no video stream", path.display()))
}

/// What the reader thread shares with the renderer: the newest frame and the counters.
struct Slot {
    /// The newest frame (RGBA, `width * height * 4` bytes). The reader swaps its freshly filled buffer with this one, so
    /// no frame is ever allocated after start-up.
    frame: Vec<u8>,
    /// `frame` has not been taken by the renderer yet.
    fresh: bool,
    /// ffmpeg's output ended.
    ended: bool,
    /// Frames that were replaced before the renderer took them.
    dropped: u64,
    frames: u64,
}

type Shared = (Mutex<Slot>, Condvar);

/// A running decoder. Dropping it stops ffmpeg.
pub struct Player {
    child: Child,
    shared: Arc<Shared>,
    reader: Option<JoinHandle<()>>,
    pub width: u32,
    pub height: u32,
}

/// The nearest size ffmpeg's RGBA scaling and the players accept: even, at least 2.
pub fn even(v: u32) -> u32 {
    v.max(2) & !1
}

/// The ffmpeg arguments: loop forever at the file's own rate, no audio, scaled to `w`x`h`, raw RGBA on stdout.
fn args(path: &Path, w: u32, h: u32, hwdec: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = ["-v", "error", "-nostdin"].map(String::from).into();
    if let Some(h) = hwdec.filter(|h| !h.is_empty() && *h != "no" && *h != "none") {
        a.extend(["-hwaccel".into(), h.into()]);
    }
    a.extend(["-re".into(), "-stream_loop".into(), "-1".into(), "-i".into(), path.display().to_string()]);
    a.extend(["-an", "-sn", "-vf"].map(String::from));
    a.push(format!("scale={w}:{h}:flags=bilinear,format=rgba"));
    a.extend(["-f", "rawvideo", "-"].map(String::from));
    a
}

impl Player {
    /// Start decoding `path` at `w`x`h` (rounded with [`even`]; see `width`/`height`). `hwdec` is an ffmpeg `-hwaccel`
    /// name (`auto`, `vaapi`, ...); `None` decodes in software.
    pub fn open(path: &Path, w: u32, h: u32, hwdec: Option<&str>) -> Result<Self, String> {
        let (w, h) = (even(w), even(h));
        let mut child = Command::new("ffmpeg")
            .args(args(path, w, h, hwdec))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("video wallpapers need ffmpeg in PATH: {e}"))?;
        let mut out = child.stdout.take().ok_or("ffmpeg has no stdout")?;
        let size = (w as usize) * (h as usize) * 4;
        let shared =
            Arc::new((Mutex::new(Slot { frame: vec![0; size], fresh: false, ended: false, dropped: 0, frames: 0 }), Condvar::new()));
        let reader_shared = shared.clone();
        let reader = std::thread::Builder::new()
            .name("video-reader".into())
            .spawn(move || {
                let (slot, ready) = &*reader_shared;
                let mut buf = vec![0u8; size];
                while out.read_exact(&mut buf).is_ok() {
                    let mut s = slot.lock().unwrap();
                    std::mem::swap(&mut s.frame, &mut buf);
                    if s.fresh {
                        s.dropped += 1;
                    }
                    s.frames += 1;
                    s.fresh = true;
                    ready.notify_all();
                }
                slot.lock().unwrap().ended = true;
                ready.notify_all();
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { child, shared, reader: Some(reader), width: w, height: h })
    }

    /// Run `f` on the newest frame (RGBA, `width * height * 4` bytes) if the caller has not seen it yet. The decoder
    /// keeps going meanwhile but cannot publish its next frame until `f` returns.
    pub fn with_new_frame<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let mut s = self.shared.0.lock().unwrap();
        if !s.fresh {
            return None;
        }
        s.fresh = false;
        Some(f(&s.frame))
    }

    /// Wait up to `timeout` for a frame the caller has not seen (the first one takes a moment: ffmpeg starts, opens
    /// and decodes). Returns early, with `false`, when ffmpeg ended.
    pub fn wait_new_frame(&self, timeout: Duration) -> bool {
        let (slot, ready) = &*self.shared;
        let (s, _) = ready.wait_timeout_while(slot.lock().unwrap(), timeout, |s| !s.fresh && !s.ended).unwrap();
        s.fresh
    }

    /// (frames decoded, frames the renderer never saw)
    pub fn counters(&self) -> (u64, u64) {
        let s = self.shared.0.lock().unwrap();
        (s.frames, s.dropped)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // a stopped process still dies of SIGKILL
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_output() {
        let i = parse_probe("3840,2160,30000/1001\n").unwrap();
        assert_eq!((i.width, i.height), (3840, 2160));
        assert!((i.fps - 29.97).abs() < 0.01);
        assert_eq!(parse_probe("1280,720,0/0").unwrap().fps, 30.0);
        assert!(parse_probe("").is_none());
        assert!(parse_probe("0,0,30/1").is_none());
    }

    #[test]
    fn command_line() {
        let a = args(Path::new("a.mp4"), 640, 360, Some("auto"));
        let s = a.join(" ");
        assert!(s.contains("-hwaccel auto -re -stream_loop -1 -i a.mp4"));
        assert!(s.contains("scale=640:360"));
        assert!(!args(Path::new("a.mp4"), 2, 2, Some("no")).join(" ").contains("-hwaccel"));
        assert!(!args(Path::new("a.mp4"), 2, 2, None).join(" ").contains("-hwaccel"));
    }

    /// Decode a generated clip end to end (skipped without ffmpeg).
    #[test]
    fn decodes_a_generated_clip() {
        let dir = std::env::temp_dir().join(format!("we-video-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("c.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "color=c=red:s=64x48:r=25:d=1", "-pix_fmt", "yuv420p", "-y"])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        let info = probe(&clip).unwrap();
        assert_eq!((info.width, info.height, info.fps), (64, 48, 25.0));
        let p = Player::open(&clip, 32, 24, None).unwrap();
        assert!(p.wait_new_frame(Duration::from_secs(4)), "no frame");
        let f = p.with_new_frame(|f| f.to_vec()).expect("a frame");
        assert_eq!(f.len(), 32 * 24 * 4);
        assert!(f[0] > 200 && f[1] < 60 && f[2] < 60 && f[3] == 255, "pixel {:?}", &f[..4]);
        assert!(p.with_new_frame(|_| ()).is_none() || p.counters().0 > 1, "a frame is handed out once");
        drop(p);
        let _ = std::fs::remove_dir_all(dir);
    }
}
