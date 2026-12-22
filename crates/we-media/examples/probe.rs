//! Print what the media thread sees (`cargo run -p we-media --example probe`).
fn main() {
    let media = we_media::Media::new();
    let mut w = media.watch();
    let start = std::time::Instant::now();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Some(u) = w.poll() {
            println!(
                "[{:5.2}s] {:?} metadata={} cover={:?}",
                start.elapsed().as_secs_f32(),
                u.info,
                u.metadata,
                u.cover.as_ref().map(|c| c.as_ref().map(|c| (c.width, c.height)))
            );
        }
    }
}
