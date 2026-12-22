//! A fake MPRIS player for testing (`org.mpris.MediaPlayer2.we_mock`): cycles through the given cover images, one
//! track every few seconds (playing for the first half of it, paused for the second) and announces each change with
//! `PropertiesChanged`. Run it on a private bus (`dbus-run-session`) so it does not show up in the desktop.
//!
//!     mock_player <seconds per track> cover1.png [cover2.png ...]
//!
//! A cover may also be a full URL (`https://...`), to try the download.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::{Connection, OwnedVariant, Variant};

struct Track {
    status: String,
    meta: HashMap<String, OwnedVariant>,
}

struct Player(Arc<Mutex<Track>>);

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.0.lock().unwrap().status.clone()
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedVariant> {
        self.0.lock().unwrap().meta.iter().map(|(k, v)| (k.clone(), v.try_clone().unwrap())).collect()
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        42_000_000
    }
}

/// Answer calls to `player` on a thread of its own, for as long as the program runs.
fn serve(player: Player) -> Connection {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        zbus::block_on(async {
            let conn = zbus::connection::Builder::session()
                .name("org.mpris.MediaPlayer2.we_mock")
                .serve_at("/org/mpris/MediaPlayer2", player)
                .build()
                .await
                .unwrap();
            send.send(conn.clone()).unwrap();
            conn.closed().await;
        });
    });
    receive.recv().expect("a session bus")
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let secs: u64 = args.first().and_then(|s| s.parse().ok()).expect("seconds per track");
    let covers = &args[1..];
    let state = Arc::new(Mutex::new(Track { status: "Stopped".into(), meta: HashMap::new() }));
    let conn = serve(Player(state.clone()));
    let value = |v: Variant| OwnedVariant::try_from(v).unwrap();
    let announce = |what: &str| {
        let changed: HashMap<&str, Variant> = HashMap::from([(what, Variant::from(0u8))]);
        zbus::block_on(conn.emit_signal(
            None::<&str>,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            &("org.mpris.MediaPlayer2.Player", changed, Vec::<&str>::new()),
        ))
        .unwrap();
    };
    let mut n = 0usize;
    loop {
        let mut t = state.lock().unwrap();
        t.status = "Playing".into();
        t.meta.clear();
        t.meta.insert("xesam:title".into(), value(Variant::from(format!("Track {n}"))));
        t.meta.insert("xesam:artist".into(), value(Variant::from(vec!["Mock Artist".to_string()])));
        t.meta.insert("xesam:album".into(), value(Variant::from("Mock Album")));
        t.meta.insert("mpris:length".into(), value(Variant::from(180_000_000i64)));
        if !covers.is_empty() {
            let cover = &covers[n % covers.len()];
            let url = if cover.contains("://") { cover.clone() } else { format!("file://{cover}") };
            t.meta.insert("mpris:artUrl".into(), value(Variant::from(url)));
        }
        eprintln!("mock: track {n}");
        drop(t);
        announce("Metadata");
        std::thread::sleep(std::time::Duration::from_millis(secs * 500));
        state.lock().unwrap().status = "Paused".into();
        eprintln!("mock: paused");
        announce("PlaybackStatus");
        std::thread::sleep(std::time::Duration::from_millis(secs * 500));
        n += 1;
    }
}
