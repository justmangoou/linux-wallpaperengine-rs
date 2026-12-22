//! Plays a sound file through the real audio server and prints what the spectrum analyser hears.
//!
//! `cargo run --release -p we-audio --example probe -- file.mp3 [seconds] [loop|random]`
//! Use `PULSE_SINK=<null sink>` and `WE_AUDIO_MONITOR=<null sink>.monitor` to test without making a sound.

use std::time::{Duration, Instant};
use we_audio::{Audio, Mode, Options, Spec};

fn main() {
    env_logger_init();
    let mut args = std::env::args().skip(1);
    let file = args.next().expect("usage: probe <file> [seconds] [loop|random]");
    let secs: f32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(4.0);
    let mode = if args.next().as_deref() == Some("random") { Mode::Random { min: 0.5, max: 1.0 } } else { Mode::Loop };
    let data: we_audio::Data = we_audio::Data::Memory(std::fs::read(&file).expect("read").into());

    let automute = std::env::var_os("PROBE_AUTOMUTE").is_some();
    let audio = Audio::new(Options { volume: 0.5, automute, ..Options::default() });
    audio.set_sounds("probe", vec![Spec { key: "a".into(), object: 1, data, volume: 1.0, mode, silent: false }]);
    let _lease = audio.lease("probe");
    let mut spectrum = audio.spectrum().expect("spectrum");
    let start = Instant::now();
    let mut last = Instant::now();
    while start.elapsed().as_secs_f32() < secs {
        std::thread::sleep(Duration::from_millis(250));
        let dt = last.elapsed().as_secs_f32();
        last = Instant::now();
        let b = spectrum.bands(dt.max(1.0));
        let peak = b.left.iter().cloned().fold(0.0, f32::max);
        let bars: String = b.left.iter().step_by(4).map(|v| [' ', '.', ':', '|', '#'][(v * 4.0).round() as usize % 5]).collect();
        println!("{:5.2}s peak {peak:.2} others_playing {} [{bars}]", start.elapsed().as_secs_f32(), audio.others_playing());
    }
}

fn env_logger_init() {
    // no logger dependency in this crate: print warnings to stderr through a minimal logger
    struct L;
    impl log::Log for L {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Info
        }
        fn log(&self, r: &log::Record) {
            eprintln!("[{}] {}", r.level(), r.args());
        }
        fn flush(&self) {}
    }
    let _ = log::set_logger(&L).map(|_| log::set_max_level(log::LevelFilter::Info));
}
