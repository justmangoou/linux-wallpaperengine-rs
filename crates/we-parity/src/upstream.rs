//! Runs the upstream `linux-wallpaperengine` to produce reference screenshots.
//!
//! Upstream never exits after `--screenshot`, and some wallpapers fail outright, so each
//! run is supervised: success = a decodable PNG appeared; we then kill *our own* child.

use crate::corpus::Item;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    /// Process exited before producing a screenshot.
    Failed,
    /// Neither screenshot nor exit within the timeout.
    Timeout,
    /// Unsupported content type for this harness (e.g. web).
    Skipped,
}

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub seconds: f64,
    pub screenshot: Option<PathBuf>,
    pub log: PathBuf,
    /// First error-looking lines from the upstream log, for quick triage.
    pub errors: Vec<String>,
}

pub struct Params<'a> {
    pub binary: &'a str,
    pub width: u32,
    pub height: u32,
    pub delay_frames: u32,
    pub timeout: Duration,
    pub extra: &'a [String],
}

pub fn run(item: &Item, out_dir: &Path, p: &Params) -> std::io::Result<Outcome> {
    std::fs::create_dir_all(out_dir)?;
    let png = out_dir.join(format!("{}.png", item.id));
    let log = out_dir.join(format!("{}.log", item.id));
    let _ = std::fs::remove_file(&png);

    let base = Outcome {
        id: item.id.clone(),
        title: item.title.clone(),
        kind: item.kind.clone(),
        status: Status::Skipped,
        exit_code: None,
        seconds: 0.0,
        screenshot: None,
        log: log.clone(),
        errors: vec![],
    };
    // web needs CEF; empty kind = preset-only item (upstream cannot launch it either)
    if item.kind == "web" || item.kind.is_empty() {
        return Ok(base);
    }

    let logf = std::fs::File::create(&log)?;
    let mut child = Command::new(p.binary)
        .args(["--silent", "--disable-mouse", "--disable-parallax"])
        .arg("--window")
        .arg(format!("0x0x{}x{}", p.width, p.height))
        .arg("--screenshot")
        .arg(&png)
        .arg("--screenshot-delay")
        .arg(p.delay_frames.to_string())
        .args(p.extra)
        .arg(&item.id)
        .stdin(Stdio::null())
        .stdout(logf.try_clone()?)
        .stderr(logf)
        .spawn()?;

    let start = Instant::now();
    let mut stable: Option<(u64, Instant)> = None;
    let (status, exit_code) = loop {
        if let Some(st) = child.try_wait()? {
            // Exited: ok only if a valid screenshot exists.
            let ok = png_valid(&png);
            break (if ok { Status::Ok } else { Status::Failed }, st.code());
        }
        if let Ok(md) = std::fs::metadata(&png) {
            let len = md.len();
            match stable {
                Some((l, since)) if l == len && len > 0 => {
                    if since.elapsed() > Duration::from_millis(400) && png_valid(&png) {
                        let _ = child.kill();
                        let _ = child.wait();
                        break (Status::Ok, None);
                    }
                }
                _ => stable = Some((len, Instant::now())),
            }
        }
        if start.elapsed() > p.timeout {
            let _ = child.kill();
            let _ = child.wait();
            break (if png_valid(&png) { Status::Ok } else { Status::Timeout }, None);
        }
        std::thread::sleep(Duration::from_millis(100));
    };

    let errors = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("error") || l.contains("failed") || l.contains("cannot")
        })
        .take(5)
        .map(str::to_owned)
        .collect();

    Ok(Outcome {
        status,
        exit_code,
        seconds: start.elapsed().as_secs_f64(),
        screenshot: (status == Status::Ok).then_some(png),
        errors,
        ..base
    })
}

fn png_valid(p: &Path) -> bool {
    image::open(p).is_ok()
}
