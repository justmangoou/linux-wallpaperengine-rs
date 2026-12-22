//! What the desktop is playing right now, from the MPRIS D-Bus interface (`org.mpris.MediaPlayer2.*`): title, artist,
//! album, playback state, position and the cover. Wallpapers use it through script events (`mediaPropertiesChanged`
//! ...) and the `$mediaThumbnail` texture.
//!
//! One thread reads the players when the bus says something changed (`PropertiesChanged`, `Seeked`, a player
//! appearing or leaving) and, while a track plays, once a second for its position; it works only while somebody holds
//! a [`Watcher`] and stays idle without a session bus. Covers load from `file://` URLs (as in upstream) and from `http(s)://`
//! ones (Spotify and web players), fetched once per track by that thread.
//!
//! zbus is async only. Both threads here have nothing else to do, so each drives its own connection with
//! `zbus::block_on`.

use futures_core::Stream;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use zbus::proxy::{self, CacheProperties};
use zbus::{fdo::DBusProxy, Connection, OwnedVariant, Proxy};

/// Playback state of the current player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    #[default]
    Stopped = 0,
    Playing = 1,
    Paused = 2,
}

/// What the desktop's media player is playing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub state: State,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// `mpris:artUrl` as the player gave it.
    pub art_url: Option<String>,
    /// Seconds.
    pub duration: f64,
    /// Seconds.
    pub position: f64,
}

/// A decoded cover, RGBA8.
pub struct Cover {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    wanted: AtomicUsize,
    stop: AtomicBool,
    /// A bus listener is running: changes arrive as signals, so polling can be rare.
    listening: AtomicBool,
    state: Mutex<Published>,
    /// Something happened that the reader thread should look at (a signal, a new watcher, shutdown).
    dirty: Mutex<bool>,
    wake: Condvar,
}

impl Shared {
    fn poke(&self) {
        *self.dirty.lock().unwrap() = true;
        self.wake.notify_all();
    }

    /// Wait until poked or `d` is over; true when poked.
    fn sleep(&self, d: Duration) -> bool {
        let g = self.dirty.lock().unwrap();
        let (mut g, _) = self.wake.wait_timeout_while(g, d, |dirty| !*dirty).unwrap();
        std::mem::take(&mut *g)
    }
}

#[derive(Default)]
struct Published {
    info: Info,
    cover: Option<Arc<Cover>>,
    /// Bumped when anything but the position changed.
    rev: u64,
    /// Bumped when the cover changed (a new one, or none any more).
    cover_rev: u64,
    pos_rev: u64,
}

/// The media engine of the process; cheap to clone, the thread stops with the last clone.
#[derive(Clone)]
pub struct Media {
    sh: Arc<Shared>,
    started: Arc<std::sync::Once>,
    _stop: Arc<StopOnDrop>,
}

struct StopOnDrop(Arc<Shared>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::Relaxed);
        self.0.poke();
    }
}

impl Default for Media {
    fn default() -> Self {
        Self::new()
    }
}

impl Media {
    pub fn new() -> Self {
        let sh = Arc::new(Shared::default());
        Self { _stop: Arc::new(StopOnDrop(sh.clone())), sh, started: Arc::new(std::sync::Once::new()) }
    }

    /// Start following the media players until the watcher is dropped.
    pub fn watch(&self) -> Watcher {
        let sh = self.sh.clone();
        self.started.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("media".into()).spawn(move || poll_loop(sh)) {
                log::warn!("cannot start the media thread: {e}");
            }
        });
        self.sh.wanted.fetch_add(1, Ordering::Relaxed);
        self.sh.poke();
        Watcher { sh: self.sh.clone(), seen: (0, 0, 0), first: true }
    }
}

/// What changed since the last [`Watcher::poll`].
pub struct Update {
    pub info: Info,
    /// State, title, artist, album or cover changed (not just the position).
    pub metadata: bool,
    /// The cover changed: `Some(None)` = no cover now.
    pub cover: Option<Option<Arc<Cover>>>,
}

pub struct Watcher {
    sh: Arc<Shared>,
    seen: (u64, u64, u64),
    first: bool,
}

impl Watcher {
    /// The changes since the previous call, `None` when nothing changed. The first call always reports the state
    /// (also "nothing playing"), so scripts learn the starting point.
    pub fn poll(&mut self) -> Option<Update> {
        let p = self.sh.state.lock().unwrap();
        let now = (p.rev, p.cover_rev, p.pos_rev);
        if now == self.seen && !self.first {
            return None;
        }
        let up = Update {
            info: p.info.clone(),
            metadata: self.first || now.0 != self.seen.0,
            cover: (self.first || now.1 != self.seen.1).then(|| p.cover.clone()),
        };
        self.seen = now;
        self.first = false;
        Some(up)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.sh.wanted.fetch_sub(1, Ordering::Relaxed);
        self.sh.poke();
    }
}

const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

fn poll_loop(sh: Arc<Shared>) {
    let mut conn: Option<Connection> = None;
    let mut art: Option<String> = None;
    let mut warned = false;
    let mut listener_started = false;
    while !sh.stop.load(Ordering::Relaxed) {
        if sh.wanted.load(Ordering::Relaxed) == 0 {
            sh.sleep(Duration::from_secs(60));
            continue;
        }
        if conn.is_none() {
            match zbus::block_on(Connection::session()) {
                Ok(c) => {
                    conn = Some(c);
                    warned = false;
                }
                Err(e) => {
                    if !std::mem::replace(&mut warned, true) {
                        log::warn!("no session bus, media information stays empty: {e}");
                    }
                    sh.sleep(Duration::from_secs(5));
                    continue;
                }
            }
        }
        if !listener_started {
            listener_started = true;
            let l = sh.clone();
            if let Err(e) = std::thread::Builder::new().name("media-signals".into()).spawn(move || listen(l)) {
                log::warn!("cannot listen for media changes, polling instead: {e}");
            }
        }
        let c = conn.as_ref().unwrap();
        match zbus::block_on(read_player(c)) {
            Ok(info) => publish(&sh, info, &mut art),
            Err(_) => conn = None,
        }
        // a playing track has a moving position, which no signal reports; otherwise only signals matter (the long
        // timeout is a safety net for players that do not send them), or a second without a listener
        let playing = sh.state.lock().unwrap().info.state == State::Playing;
        let wait = if !sh.listening.load(Ordering::Relaxed) || playing { Duration::from_secs(1) } else { Duration::from_secs(30) };
        if sh.sleep(wait) {
            // players send their properties one by one: let the burst finish
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Wake the reader thread on every signal that can change what is playing.
fn listen(sh: Arc<Shared>) {
    if let Err(e) = zbus::block_on(forward_signals(&sh)) {
        log::warn!("cannot listen for media changes, polling instead: {e}");
    }
    sh.listening.store(false, Ordering::Relaxed);
}

/// Subscribe to the players' signals and poke the reader thread for each one, until the bus goes away.
async fn forward_signals(sh: &Shared) -> zbus::Result<()> {
    use zbus::{message::Type, MatchRule, MessageStream};
    let conn = Connection::session().await?;
    let bus = DBusProxy::new(&conn).await?;
    let signal = || MatchRule::builder().msg_type(Type::Signal);
    let rules = [
        signal().interface("org.freedesktop.DBus.Properties").member("PropertiesChanged").path("/org/mpris/MediaPlayer2"),
        signal().interface(PLAYER).member("Seeked"),
        signal()
            .sender("org.freedesktop.DBus")
            .interface("org.freedesktop.DBus")
            .member("NameOwnerChanged")
            .arg0ns("org.mpris.MediaPlayer2"),
    ];
    for rule in rules {
        bus.add_match_rule(rule.build()?).await?;
    }
    sh.listening.store(true, Ordering::Relaxed);
    let mut messages = MessageStream::from(conn);
    while let Some(Ok(_)) = std::future::poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)).await {
        if sh.stop.load(Ordering::Relaxed) {
            break;
        }
        sh.poke();
    }
    Ok(())
}

fn publish(sh: &Shared, info: Info, art: &mut Option<String>) {
    // decode the cover outside the lock, only when its URL changed
    let new_cover = if *art != info.art_url {
        *art = info.art_url.clone();
        Some(info.art_url.as_deref().and_then(load_cover).map(Arc::new))
    } else {
        None
    };
    let mut p = sh.state.lock().unwrap();
    let mut same = p.info.clone();
    same.position = info.position;
    if same != info {
        p.rev += 1;
    } else if (p.info.position - info.position).abs() >= 1.0 {
        p.pos_rev += 1;
    }
    if let Some(c) = new_cover {
        p.cover = c;
        p.cover_rev += 1;
        p.rev += 1;
    }
    p.info = info;
}

/// The best player: one that plays, else one that is paused, else any.
async fn read_player(c: &Connection) -> zbus::Result<Info> {
    let names = DBusProxy::new(c).await?.list_names().await?;
    let mut best: Option<(u8, Info)> = None;
    for n in names.iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")) {
        // no cache: it lives on signals, and nobody drives this connection between two reads
        let player = proxy::Builder::<Proxy>::new(c)
            .destination(n.as_str())
            .path("/org/mpris/MediaPlayer2")
            .interface(PLAYER)
            .cache_properties(CacheProperties::No)
            .build()
            .await;
        let Ok(player) = player else { continue };
        let Ok(status) = player.get_property::<String>("PlaybackStatus").await else { continue };
        let state = match status.as_str() {
            "Playing" => State::Playing,
            "Paused" => State::Paused,
            _ => State::Stopped,
        };
        let rank = match state {
            State::Playing => 0,
            State::Paused => 1,
            State::Stopped => 2,
        };
        if best.as_ref().is_some_and(|(r, _)| *r <= rank) {
            continue;
        }
        let md: HashMap<String, OwnedVariant> = player.get_property("Metadata").await.unwrap_or_default();
        let text = |k: &str| md.get(k).and_then(|v| <&str>::try_from(v).ok()).unwrap_or_default().to_string();
        let artist = md
            .get("xesam:artist")
            .and_then(|v| Vec::<String>::try_from(v.try_clone().ok()?).ok())
            .map(|a| a.join(", "))
            .or_else(|| md.get("xesam:artist").and_then(|v| <&str>::try_from(v).ok()).map(str::to_string))
            .unwrap_or_default();
        let micros = |v: &OwnedVariant| i64::try_from(v).ok().or_else(|| u64::try_from(v).ok().map(|x| x as i64));
        let info = Info {
            state,
            title: text("xesam:title"),
            artist,
            album: text("xesam:album"),
            art_url: Some(text("mpris:artUrl")).filter(|s| !s.is_empty()),
            duration: md.get("mpris:length").and_then(micros).unwrap_or(0) as f64 / 1e6,
            position: player.get_property::<i64>("Position").await.unwrap_or(0) as f64 / 1e6,
        };
        best = Some((rank, info));
    }
    Ok(best.map(|(_, i)| i).unwrap_or_default())
}

/// Biggest cover download accepted, and how long one may take to connect and to answer.
const MAX_COVER_BYTES: u64 = 16 << 20;
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Load a cover from a `file://` or `http(s)://` URL, at most 4096 px wide so a huge image cannot eat the memory.
fn load_cover(url: &str) -> Option<Cover> {
    let img = if let Some(path) = url.strip_prefix("file://") {
        let path = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
        image::open(path.as_ref()).ok()?
    } else if url.starts_with("https://") || url.starts_with("http://") {
        image::load_from_memory(&download(url)?).ok()?
    } else {
        return None;
    };
    let img = if img.width() > 4096 || img.height() > 4096 { img.thumbnail(4096, 4096) } else { img };
    let img = img.to_rgba8();
    Some(Cover { width: img.width(), height: img.height(), rgba: img.into_raw() })
}

/// The body of `url`, when the server answers with a success status in time and within [`MAX_COVER_BYTES`].
fn download(url: &str) -> Option<Vec<u8>> {
    use ureq::tls::TlsConfig;
    // rustls prefers AWS-LC for its post-quantum algorithms, which album covers can do without
    #[expect(deprecated)]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(FETCH_TIMEOUT))
        .timeout_per_read(Some(FETCH_TIMEOUT))
        .tls_config(TlsConfig::builder().unversioned_rustls_crypto_provider(crypto).build())
        .build()
        .new_agent();
    let body = agent.get(url).call().and_then(|mut r| r.body_mut().with_config().limit(MAX_COVER_BYTES).read_to_vec());
    body.inspect_err(|e| log::debug!("cover {url}: {e}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_reports_the_first_state_then_only_changes() {
        let m = Media::new();
        let mut w = Watcher { sh: m.sh.clone(), seen: (0, 0, 0), first: true };
        m.sh.wanted.fetch_add(1, Ordering::Relaxed);
        let first = w.poll().unwrap();
        assert!(first.metadata && matches!(first.cover, Some(None)));
        assert!(w.poll().is_none());
        let mut art = None;
        publish(&m.sh, Info { title: "a".into(), ..Default::default() }, &mut art);
        let up = w.poll().unwrap();
        assert!(up.metadata && up.cover.is_none() && up.info.title == "a");
        // the position alone is a smaller change
        publish(&m.sh, Info { title: "a".into(), position: 5.0, ..Default::default() }, &mut art);
        let up = w.poll().unwrap();
        assert!(!up.metadata);
        publish(&m.sh, Info { title: "a".into(), position: 5.2, ..Default::default() }, &mut art);
        assert!(w.poll().is_none(), "sub-second drift is not reported");
    }

    #[test]
    fn covers_load_from_file_urls() {
        let path = std::env::temp_dir().join(format!("we media cover {}.png", std::process::id()));
        image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255])).save(&path).unwrap();
        let url = format!("file://{}", path.display().to_string().replace(' ', "%20"));
        let c = load_cover(&url).unwrap();
        assert_eq!((c.width, c.height, &c.rgba[..4]), (3, 2, &[10, 20, 30, 255][..]));
        assert!(load_cover("file:///does/not/exist.png").is_none());
        assert!(load_cover("ftp://example.com/x.png").is_none());
        std::fs::remove_file(path).unwrap();
    }

    /// Serve `responses` one connection each on a local port; the URL of the server.
    fn serve(responses: Vec<Vec<u8>>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for response in responses {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                s.write_all(&response).unwrap();
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn http_ok(content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut r =
            format!("HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len())
                .into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn covers_download_from_http_urls() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(4, 3, image::Rgba([200, 100, 50, 255])).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let base = serve(vec![
            http_ok("image/png", png.get_ref()),
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
            http_ok("image/png", b"this is not an image"),
        ]);
        let c = load_cover(&format!("{base}/cover.png")).expect("a served png");
        assert_eq!((c.width, c.height, &c.rgba[..4]), (4, 3, &[200, 100, 50, 255][..]));
        assert!(load_cover(&format!("{base}/missing.png")).is_none(), "an error status is no cover");
        assert!(load_cover(&format!("{base}/garbage.png")).is_none(), "an undecodable body is no cover");
        assert!(load_cover("http://127.0.0.1:1/unreachable.png").is_none());
    }

    /// Needs the internet: `cargo test -p we-media -- --ignored`. Checks the TLS path against a real server.
    #[test]
    #[ignore]
    fn covers_download_over_https() {
        let c = load_cover("https://www.rust-lang.org/logos/rust-logo-512x512.png").expect("an https cover");
        assert_eq!((c.width, c.height), (512, 512));
    }
}
