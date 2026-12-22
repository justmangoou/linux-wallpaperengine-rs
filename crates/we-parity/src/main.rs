//! `parity`: differential-testing harness against upstream linux-wallpaperengine.

mod bench;
mod corpus;
mod metrics;
mod structure;
mod upstream;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List installed Steam Workshop items found on this machine.
    List,
    /// Run upstream over the corpus and store reference screenshots + a manifest.
    Baseline {
        /// Output directory (default: ./target/parity/baseline)
        #[arg(long, default_value = "target/parity/baseline")]
        out: PathBuf,
        #[arg(long, default_value = "1280x720")]
        size: String,
        /// Frames upstream waits before taking the screenshot.
        #[arg(long, default_value_t = 30)]
        delay: u32,
        /// Per-wallpaper timeout in seconds.
        #[arg(long, default_value_t = 45)]
        timeout: u64,
        #[arg(long, default_value = "linux-wallpaperengine")]
        upstream_bin: String,
        /// Extra args passed to upstream (repeatable), e.g. --extra=--disable-particles
        #[arg(long = "extra")]
        extra: Vec<String>,
        /// Only these workshop ids (default: all).
        ids: Vec<String>,
    },
    /// Diff upstream's `--dump-structure` against our scene parser for the corpus.
    Structure {
        #[arg(long, default_value = "target/parity/structure")]
        out: PathBuf,
        #[arg(long, default_value = "linux-wallpaperengine")]
        upstream_bin: String,
        ids: Vec<String>,
    },
    /// Render every baselined wallpaper with our renderer and compare against the upstream screenshots.
    RenderCompare {
        #[arg(long, default_value = "target/parity/baseline")]
        baseline: PathBuf,
        #[arg(long, default_value = "target/parity/ours")]
        out: PathBuf,
        /// Our CLI binary (default: next to this executable)
        #[arg(long)]
        ours_bin: Option<PathBuf>,
        /// Minimum SSIM for a wallpaper to count as passing.
        #[arg(long, default_value_t = 0.9)]
        min_ssim: f64,
        ids: Vec<String>,
    },
    /// Resource comparison: upstream vs ours in same-size windows (CPU, RSS, GPU of just those processes).
    Bench(BenchOpts),
    /// Approve our current renders as local goldens (regression baseline that replaces upstream where upstream is wrong).
    Bless {
        #[arg(long, default_value = "target/parity/ours")]
        from: PathBuf,
        #[arg(long, default_value = "target/parity/golden")]
        to: PathBuf,
        ids: Vec<String>,
    },
    /// Find the integer (dx,dy) shift of `b` that best matches `a` inside a region (debug aid).
    Align {
        a: PathBuf,
        b: PathBuf,
        /// x,y,w,h region (default: central area)
        #[arg(long)]
        region: Option<String>,
        #[arg(long, default_value_t = 8)]
        range: i32,
    },
    /// Compare two PNGs and print metrics (optionally writing a diff image).
    Compare {
        a: PathBuf,
        b: PathBuf,
        #[arg(long)]
        diff: Option<PathBuf>,
        #[arg(long, default_value_t = 4)]
        threshold: u8,
    },
}

#[derive(clap::Args)]
struct BenchOpts {
    #[arg(long, default_value = "linux-wallpaperengine")]
    upstream_bin: String,
    #[arg(long)]
    ours_bin: Option<PathBuf>,
    #[arg(long, default_value = "1280x720")]
    size: String,
    #[arg(long, default_value_t = 30)]
    fps: u32,
    #[arg(long, default_value_t = 6)]
    warmup: u64,
    #[arg(long, default_value_t = 20)]
    seconds: u64,
    #[arg(long, default_value = "target/parity/bench.md")]
    out: PathBuf,
    ids: Vec<String>,
}

/// Our CLI binary: the one given, else the one built next to this executable.
fn our_binary(explicit: Option<PathBuf>) -> Result<PathBuf> {
    match explicit {
        Some(path) => Ok(path),
        None => Ok(std::env::current_exe()?.with_file_name("linux-wallpaperengine-rs")),
    }
}

/// The installed workshop items with these ids (all of them when `ids` is empty).
fn selected_items(ids: &[String]) -> Vec<corpus::Item> {
    let mut items = corpus::discover();
    if !ids.is_empty() {
        items.retain(|i| ids.contains(&i.id));
    }
    items
}

fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s.split_once('x').context("size must be WxH")?;
    Ok((w.parse()?, h.parse()?))
}

fn list() -> Result<()> {
    for item in corpus::discover() {
        println!("{:<12} {:<6} {}", item.id, item.kind, item.title);
    }
    Ok(())
}

fn baseline(
    out: PathBuf,
    size: String,
    delay: u32,
    timeout: u64,
    upstream_bin: String,
    extra: Vec<String>,
    ids: Vec<String>,
) -> Result<()> {
    check_upstream(&upstream_bin)?;
    let (width, height) = parse_size(&size)?;
    // upstream silently drops --screenshot when given a relative path
    let out = std::path::absolute(out)?;
    let items = selected_items(&ids);
    if items.is_empty() {
        bail!("no wallpapers found");
    }
    let params = upstream::Params {
        binary: &upstream_bin,
        width,
        height,
        delay_frames: delay,
        timeout: Duration::from_secs(timeout),
        extra: &extra,
    };
    let mut results = vec![];
    for item in &items {
        eprint!("{:<12} {:<6} {:<40} ", item.id, item.kind, item.title.chars().take(40).collect::<String>());
        let o = upstream::run(item, &out, &params)?;
        eprintln!("{:?} ({:.1}s)", o.status, o.seconds);
        results.push(o);
    }
    let manifest = out.join("manifest.json");
    std::fs::write(&manifest, serde_json::to_vec_pretty(&results)?)?;
    let ok = results.iter().filter(|r| r.status == upstream::Status::Ok).count();
    eprintln!("\n{ok}/{} ok -> {}", results.len(), manifest.display());
    Ok(())
}

fn bench_cmd(opts: BenchOpts) -> Result<()> {
    let BenchOpts { upstream_bin, ours_bin, size, fps, warmup, seconds, out, ids } = opts;
    check_upstream(&upstream_bin)?;
    let (width, height) = parse_size(&size)?;
    let ours_bin = our_binary(ours_bin)?;
    let mut items = selected_items(&ids);
    items.retain(|i| i.kind != "web" && !i.kind.is_empty());
    let run = bench::Run {
        upstream_bin: &upstream_bin,
        ours_bin: &ours_bin,
        width,
        height,
        fps,
        warmup: Duration::from_secs(warmup),
        window: Duration::from_secs(seconds),
    };
    let mut md = format!(
        "# Resource comparison (window {width}x{height}, {fps} fps cap, {warmup}s warm-up, {seconds}s window)\n\n| id | title | CPU% upstream | CPU% ours | RSS MB upstream | RSS MB ours | GPU MB upstream | GPU MB ours | GPU SM% upstream | GPU SM% ours |\n|---|---|---|---|---|---|---|---|---|---|\n"
    );
    for item in &items {
        eprint!("{:<12} {:<40} ", item.id, item.title.chars().take(40).collect::<String>());
        let (s, o) = bench::compare(&item.id, &run)?;
        eprintln!(
            "upstream {:.1}% / {:.0} MB (peak {:.0})   ours {:.1}% / {:.0} MB (peak {:.0})",
            s.cpu_pct, s.rss_mb_avg, s.rss_mb_peak, o.cpu_pct, o.rss_mb_avg, o.rss_mb_peak
        );
        let f = |x: &bench::Sample, a: &str| if x.alive { a.to_string() } else { "n/a".to_string() };
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            item.id,
            item.title.replace('|', "/"),
            f(&s, &format!("{:.1}", s.cpu_pct)),
            f(&o, &format!("{:.1}", o.cpu_pct)),
            f(&s, &format!("{:.0}", s.rss_mb_avg)),
            f(&o, &format!("{:.0}", o.rss_mb_avg)),
            f(&s, &format!("{:.0}", s.gpu_mem_mb)),
            f(&o, &format!("{:.0}", o.gpu_mem_mb)),
            f(&s, &format!("{:.0}", s.gpu_sm_pct)),
            f(&o, &format!("{:.0}", o.gpu_sm_pct)),
        ));
    }
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&out, &md)?;
    println!("{md}");
    Ok(())
}

fn structure_cmd(out: PathBuf, upstream_bin: String, ids: Vec<String>) -> Result<()> {
    check_upstream(&upstream_bin)?;
    let out = std::path::absolute(out)?;
    let mut items = corpus::discover();
    items.retain(|i| !i.kind.is_empty() && (ids.is_empty() || ids.contains(&i.id)));
    let mut bad = 0;
    for item in &items {
        if item.kind == "web" {
            continue;
        }
        let upstream = structure::upstream_dump(&upstream_bin, item, &out, Duration::from_secs(30))?;
        let ours = match structure::our_dump(item) {
            Ok(o) => o,
            Err(e) => {
                println!("{:<12} PARSE-ERROR {e}", item.id);
                bad += 1;
                continue;
            }
        };
        std::fs::write(out.join(format!("{}.ours.txt", item.id)), ours.join("\n"))?;
        let d = structure::diff(&upstream, &ours);
        if d.total_mismatches == 0 {
            println!("{:<12} IDENTICAL ({} lines)", item.id, d.upstream_lines);
        } else {
            bad += 1;
            println!("{:<12} DIFF upstream={} ours={} mismatching={}", item.id, d.upstream_lines, d.our_lines, d.total_mismatches);
            for (n, a, b) in &d.mismatches {
                println!("    L{n}\n      upstream: {a:?}\n      ours:  {b:?}");
            }
        }
    }
    if bad > 0 {
        bail!("{bad} wallpaper(s) differ");
    }
    Ok(())
}

fn render_compare(baseline: PathBuf, out: PathBuf, ours_bin: Option<PathBuf>, min_ssim: f64, ids: Vec<String>) -> Result<()> {
    std::fs::create_dir_all(&out)?;
    let bin = our_binary(ours_bin)?;
    let mut rows = vec![];
    for item in corpus::discover() {
        if !ids.is_empty() && !ids.contains(&item.id) {
            continue;
        }
        let upstream = baseline.join(format!("{}.png", item.id));
        if !upstream.exists() {
            continue;
        }
        let ours = std::path::absolute(out.join(format!("{}.png", item.id)))?;
        let (w, h) = image::image_dimensions(&upstream)?;
        let t = std::time::Instant::now();
        let st = std::process::Command::new(&bin)
            .args(["screenshot", &item.id])
            .arg(&ours)
            .args(["--width", &w.to_string(), "--height", &h.to_string()])
            .stderr(std::process::Stdio::null())
            .status()?;
        let secs = t.elapsed().as_secs_f32();
        let row = if st.success() && ours.exists() {
            let (ia, ib) = (image::open(&upstream)?.to_rgb8(), image::open(&ours)?.to_rgb8());
            let m = metrics::compare(&ia, &ib, 4).context("size mismatch")?;
            metrics::diff_image(&ia, &ib).unwrap().save(out.join(format!("{}.diff.png", item.id)))?;
            (item.id.clone(), item.title, Some(m), secs)
        } else {
            (item.id.clone(), item.title, None, secs)
        };
        rows.push(row);
    }
    let mut md = String::from("| id | title | SSIM | PSNR dB | >4/255 | result |\n|---|---|---|---|---|---|\n");
    let mut pass = 0;
    for (id, title, m, _) in &rows {
        match m {
            Some(m) => {
                let ok = m.ssim >= min_ssim;
                pass += ok as usize;
                md += &format!(
                    "| {id} | {title} | {:.4} | {:.1} | {:.1}% | {} |\n",
                    m.ssim,
                    m.psnr,
                    m.frac_over_threshold * 100.0,
                    if ok { "pass" } else { "below threshold" }
                );
            }
            None => md += &format!("| {id} | {title} | - | - | - | render failed |\n"),
        }
    }
    md += &format!("\n{pass}/{} at SSIM >= {min_ssim}\n", rows.len());
    std::fs::write(out.join("report.md"), &md)?;
    print!("{md}");
    Ok(())
}

fn bless(from: PathBuf, to: PathBuf, ids: Vec<String>) -> Result<()> {
    std::fs::create_dir_all(&to)?;
    let mut n = 0;
    for e in std::fs::read_dir(&from)? {
        let p = e?.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let Some(id) = name.strip_suffix(".png") else { continue };
        if id.ends_with(".diff") || (!ids.is_empty() && !ids.iter().any(|i| i == id)) {
            continue;
        }
        std::fs::copy(&p, to.join(&name))?;
        n += 1;
    }
    println!("blessed {n} render(s) into {}", to.display());
    Ok(())
}

fn align(a: PathBuf, b: PathBuf, region: Option<String>, range: i32) -> Result<()> {
    let (ia, ib) = (image::open(&a)?.to_luma8(), image::open(&b)?.to_luma8());
    let (w, h) = ia.dimensions();
    let r: Vec<u32> = match region {
        Some(r) => r.split(',').map(|v| v.parse()).collect::<Result<_, _>>()?,
        None => vec![w / 10, h / 10, w * 8 / 10, h * 4 / 10],
    };
    let mut res = vec![];
    for dy in -range..=range {
        for dx in -range..=range {
            let (mut sum, mut n) = (0f64, 0u64);
            for y in r[1]..r[1] + r[3] {
                for x in r[0]..r[0] + r[2] {
                    let (bx, by) = (x as i32 + dx, y as i32 + dy);
                    if bx < 0 || by < 0 || bx >= w as i32 || by >= h as i32 {
                        continue;
                    }
                    sum += (ia.get_pixel(x, y)[0] as f64 - ib.get_pixel(bx as u32, by as u32)[0] as f64).abs();
                    n += 1;
                }
            }
            res.push((sum / n as f64, dx, dy));
        }
    }
    res.sort_by(|p, q| p.0.partial_cmp(&q.0).unwrap());
    for (e, dx, dy) in res.iter().take(5) {
        println!("shift b by ({dx},{dy}): mean abs err {e:.3}");
    }
    let zero = res.iter().find(|r| r.1 == 0 && r.2 == 0).unwrap();
    println!("zero shift: {:.3}", zero.0);
    Ok(())
}

fn compare(a: PathBuf, b: PathBuf, diff: Option<PathBuf>, threshold: u8) -> Result<()> {
    let (ia, ib) = (image::open(&a)?.to_rgb8(), image::open(&b)?.to_rgb8());
    let Some(m) = metrics::compare(&ia, &ib, threshold) else {
        bail!("size mismatch: {:?} vs {:?}", ia.dimensions(), ib.dimensions());
    };
    println!("{}", serde_json::to_string_pretty(&m)?);
    if let Some(d) = diff {
        metrics::diff_image(&ia, &ib).unwrap().save(d)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::List => list(),
        Cmd::Baseline { out, size, delay, timeout, upstream_bin, extra, ids } => {
            baseline(out, size, delay, timeout, upstream_bin, extra, ids)
        }
        Cmd::Bench(opts) => bench_cmd(opts),
        Cmd::Structure { out, upstream_bin, ids } => structure_cmd(out, upstream_bin, ids),
        Cmd::RenderCompare { baseline, out, ours_bin, min_ssim, ids } => render_compare(baseline, out, ours_bin, min_ssim, ids),
        Cmd::Bless { from, to, ids } => bless(from, to, ids),
        Cmd::Align { a, b, region, range } => align(a, b, region, range),
        Cmd::Compare { a, b, diff, threshold } => compare(a, b, diff, threshold),
    }
}

/// Refuse an "upstream" binary that is really this project's own program (for example `/usr/bin/linux-wallpaperengine`
/// turned into a symlink to `linux-wallpaperengine-rs`): every comparison against it would be ours against ours.
fn check_upstream(bin: &str) -> Result<()> {
    let found = if bin.contains('/') {
        Some(PathBuf::from(bin))
    } else {
        std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(bin)).find(|c| c.is_file()))
    };
    let Some(path) = found else { return Ok(()) };
    let real = std::fs::canonicalize(&path).unwrap_or(path);
    if real.file_name().is_some_and(|n| n == "linux-wallpaperengine-rs") {
        bail!("--upstream-bin {bin} resolves to {}, which is this project's own program, not upstream", real.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symlink_to_our_own_binary_is_not_upstream() {
        let dir = std::env::temp_dir().join(format!("we-parity-upstream-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join("linux-wallpaperengine-rs");
        std::fs::write(&ours, "").unwrap();
        let link = dir.join("linux-wallpaperengine");
        std::os::unix::fs::symlink(&ours, &link).unwrap();
        let other = dir.join("upstream-build");
        std::fs::write(&other, "").unwrap();
        assert!(check_upstream(link.to_str().unwrap()).is_err());
        assert!(check_upstream(other.to_str().unwrap()).is_ok());
        assert!(check_upstream("/nonexistent/binary").is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
