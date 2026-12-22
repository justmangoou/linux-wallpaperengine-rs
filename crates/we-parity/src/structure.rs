//! Structure parity: upstream `--dump-structure` vs our parser's dump.

use crate::corpus::Item;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run upstream's dump (it never exits on its own) and return the dump lines.
pub fn upstream_dump(binary: &str, item: &Item, out_dir: &Path, timeout: Duration) -> std::io::Result<Vec<String>> {
    std::fs::create_dir_all(out_dir)?;
    let path = out_dir.join(format!("{}.upstream.txt", item.id));
    let f = std::fs::File::create(&path)?;
    let mut child =
        Command::new(binary).arg("--dump-structure").arg(&item.id).stdin(Stdio::null()).stdout(f).stderr(Stdio::null()).spawn()?;
    let start = Instant::now();
    let mut last = (0u64, Instant::now());
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if len != last.0 {
            last = (len, Instant::now());
        } else if len > 0 && last.1.elapsed() > Duration::from_millis(1200) {
            break; // dump complete, upstream is just idling
        }
        if start.elapsed() > timeout {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let text = std::fs::read_to_string(&path)?;
    // dump starts at the wallpaper header; earlier lines are logging
    let begin = text.find("Scene wallpaper:").or_else(|| text.find("Video wallpaper:")).or_else(|| text.find("Web wallpaper:"));
    let dump = begin.map(|b| &text[b..]).unwrap_or("");
    // stop at the first non-indented, non-header line (trailing log output)
    let mut lines = vec![];
    for (i, l) in we_scene::dump::normalize(dump).into_iter().enumerate() {
        if i > 0 && !l.starts_with('\t') {
            break;
        }
        lines.push(l);
    }
    Ok(lines)
}

pub fn our_dump(item: &Item) -> Result<Vec<String>, String> {
    let assets = we_scene::default_assets_dir();
    let w = we_scene::Wallpaper::load(&item.dir, assets.as_deref(), &[]).map_err(|e| e.to_string())?;
    let text = we_scene::dump::dump(&w);
    let mut lines = vec![];
    for (i, l) in we_scene::dump::normalize(&text).into_iter().enumerate() {
        if i > 0 && !l.starts_with('\t') {
            break;
        }
        lines.push(l);
    }
    Ok(lines)
}

pub struct Diff {
    pub upstream_lines: usize,
    pub our_lines: usize,
    /// (line number, upstream, ours) for the first few mismatches.
    pub mismatches: Vec<(usize, String, String)>,
    pub total_mismatches: usize,
}

pub fn diff(upstream: &[String], ours: &[String]) -> Diff {
    let n = upstream.len().max(ours.len());
    let mut mm = vec![];
    let mut total = 0;
    for i in 0..n {
        let (a, b) = (upstream.get(i).map(String::as_str).unwrap_or("<none>"), ours.get(i).map(String::as_str).unwrap_or("<none>"));
        if a != b {
            total += 1;
            if mm.len() < 5 {
                mm.push((i + 1, a.to_string(), b.to_string()));
            }
        }
    }
    Diff { upstream_lines: upstream.len(), our_lines: ours.len(), mismatches: mm, total_mismatches: total }
}
