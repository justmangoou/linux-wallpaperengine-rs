//! Resource comparison: run upstream and our renderer on the same wallpaper in windows of the same
//! size and frame cap, and sample CPU, memory and GPU use of just those processes.

use anyhow::{Context, Result};
use procfs::process::Process;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Debug)]
pub struct Sample {
    pub cpu_pct: f64,
    pub rss_mb_avg: f64,
    pub rss_mb_peak: f64,
    pub gpu_mem_mb: f64,
    pub gpu_sm_pct: f64,
    pub alive: bool,
}

/// `nvidia-smi pmon` row for one pid: (sm %, fb MB).
fn gpu_of(pid: u32) -> Option<(f64, f64)> {
    let out = Command::new("nvidia-smi").args(["pmon", "-c", "1", "-s", "um"]).output().ok()?;
    for l in String::from_utf8_lossy(&out.stdout).lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() > 9 && f[1] == pid.to_string() {
            let num = |s: &str| s.parse::<f64>().unwrap_or(0.0);
            return Some((num(f[3]), num(f[9])));
        }
    }
    None
}

pub fn measure(child: &mut Child, warmup: Duration, window: Duration) -> Result<Sample> {
    let pid = child.id();
    let tps = procfs::ticks_per_second() as f64;
    let start = Instant::now();
    while start.elapsed() < warmup {
        if child.try_wait()?.is_some() {
            return Ok(Sample::default());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let proc = Process::new(pid as i32).context("process vanished")?;
    let ticks = |p: &Process| p.stat().map(|s| s.utime + s.stime).unwrap_or(0);
    let (t0, w0) = (ticks(&proc), Instant::now());
    let (mut rss_sum, mut rss_n, mut rss_peak) = (0.0, 0u32, 0.0f64);
    let (mut sm_sum, mut fb_max, mut gpu_n) = (0.0, 0.0f64, 0u32);
    while w0.elapsed() < window {
        if child.try_wait()?.is_some() {
            return Ok(Sample::default());
        }
        if let Ok(s) = proc.status() {
            let mb = s.vmrss.unwrap_or(0) as f64 / 1024.0;
            rss_sum += mb;
            rss_n += 1;
            rss_peak = rss_peak.max(mb);
        }
        // pmon takes ~1 s itself, which paces this loop
        if let Some((sm, fb)) = gpu_of(pid) {
            sm_sum += sm;
            fb_max = fb_max.max(fb);
            gpu_n += 1;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let cpu = (ticks(&proc) - t0) as f64 / tps / w0.elapsed().as_secs_f64() * 100.0;
    Ok(Sample {
        cpu_pct: cpu,
        rss_mb_avg: rss_sum / rss_n.max(1) as f64,
        rss_mb_peak: rss_peak,
        gpu_mem_mb: fb_max,
        gpu_sm_pct: sm_sum / gpu_n.max(1) as f64,
        alive: true,
    })
}

fn kill(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

pub struct Run<'a> {
    pub upstream_bin: &'a str,
    pub ours_bin: &'a Path,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub warmup: Duration,
    pub window: Duration,
}

pub fn compare(id: &str, r: &Run) -> Result<(Sample, Sample)> {
    let upstream = Command::new(r.upstream_bin)
        .args(["--silent", "--disable-mouse", "--disable-parallax", "--fps"])
        .arg(r.fps.to_string())
        .arg("--window")
        .arg(format!("0x0x{}x{}", r.width, r.height))
        .arg(id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn upstream")?;
    let mut upstream = upstream;
    let s = measure(&mut upstream, r.warmup, r.window)?;
    kill(upstream);
    std::thread::sleep(Duration::from_millis(800));

    let mut ours = Command::new(r.ours_bin)
        .arg("run")
        .arg(id)
        .args(["--width", &r.width.to_string(), "--height", &r.height.to_string(), "--fps", &r.fps.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawn ours")?;
    let o = measure(&mut ours, r.warmup, r.window)?;
    kill(ours);
    Ok((s, o))
}
