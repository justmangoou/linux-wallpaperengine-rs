//! Parser for the upstream `linux-wallpaperengine` command line. Order matters there: `--bg`, `--scaling`
//! and `--clamp` apply to the most recent `--screen-root` / `--screen-span` / `--window`.

use std::path::PathBuf;

/// One screen (or window) and the settings that followed it.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Screen {
    /// Connector name (`DP-4`); `None` for the default background / a window.
    pub name: Option<String>,
    pub bg: Option<String>,
    pub scaling: Option<String>,
    pub clamp: Option<String>,
    /// `--playlist`: a playlist of the Wallpaper Engine config, shown instead of one `--bg`.
    pub playlist: Option<String>,
    /// Set when the screen came from `--screen-span`: screens with the same number show one wallpaper spanned across them.
    pub group: Option<usize>,
}

#[derive(Debug, PartialEq)]
pub struct Upstream {
    /// `--window` geometries (`XxYxWxH`).
    pub windows: Vec<String>,
    pub screens: Vec<Screen>,
    /// Positional id, or settings given before any screen.
    pub default: Screen,
    pub layer: String,
    pub fps: f32,
    pub hwdec: Option<String>,
    pub no_fullscreen_pause: bool,
    pub no_unload_on_pause: bool,
    pub fullscreen_pause_only_active: bool,
    pub fullscreen_pause_ignore_appids: Vec<String>,
    pub volume: u32,
    pub silent: bool,
    pub noautomute: bool,
    pub no_audio_processing: bool,
    pub screenshot: Option<PathBuf>,
    pub screenshot_delay: u32,
    pub assets_dir: Option<PathBuf>,
    pub disable_particles: bool,
    pub disable_mouse: bool,
    pub disable_parallax: bool,
    pub list_properties: bool,
    pub properties: Vec<(String, String)>,
    pub dump_structure: bool,
    pub render_debug: Vec<String>,
}

impl Default for Upstream {
    fn default() -> Self {
        Self {
            windows: vec![],
            screens: vec![],
            default: Screen::default(),
            layer: "bottom".into(),
            fps: 30.0,
            hwdec: None,
            no_fullscreen_pause: false,
            no_unload_on_pause: false,
            fullscreen_pause_only_active: false,
            fullscreen_pause_ignore_appids: vec![],
            volume: 15,
            silent: false,
            noautomute: false,
            no_audio_processing: false,
            screenshot: None,
            screenshot_delay: 5,
            assets_dir: None,
            disable_particles: false,
            disable_mouse: false,
            disable_parallax: false,
            list_properties: false,
            properties: vec![],
            dump_structure: false,
            render_debug: vec![],
        }
    }
}

/// Which entries `--bg` / `--scaling` / `--clamp` currently refer to.
enum Last {
    Default,
    Screens(Vec<usize>),
}

pub const SCALINGS: [&str; 4] = ["default", "stretch", "fit", "fill"];
pub const CLAMPS: [&str; 3] = ["clamp", "border", "repeat"];

/// Options that take a value which may be omitted (`nargs=0..1` in upstream): the next argument is the value
/// unless it looks like another option.
fn optional_value(it: &mut std::iter::Peekable<std::vec::IntoIter<String>>) -> Option<String> {
    if it.peek().is_some_and(|n| !n.starts_with('-') || n.parse::<f64>().is_ok()) {
        it.next()
    } else {
        None
    }
}

/// Parse the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Upstream, String> {
    let mut st = Upstream::default();
    let mut last = Last::Default;
    let mut it = args.into_iter().collect::<Vec<_>>().into_iter().peekable();
    while let Some(raw) = it.next() {
        // `--opt=value`
        let (flag, inline) = match raw.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (raw.clone(), None),
        };
        macro_rules! required {
            () => {
                match inline.clone().or_else(|| it.next()) {
                    Some(v) => v,
                    None => return Err(format!("{flag} needs a value")),
                }
            };
        }
        macro_rules! optional {
            () => {
                inline.clone().or_else(|| optional_value(&mut it))
            };
        }
        macro_rules! num {
            ($v:expr, $t:ty) => {
                $v.parse::<$t>().map_err(|_| format!("{flag}: {:?} is not a number", $v))?
            };
        }
        let current = |st: &mut Upstream, last: &Last, f: &mut dyn FnMut(&mut Screen)| match last {
            Last::Default => f(&mut st.default),
            Last::Screens(ix) => ix.iter().for_each(|&i| f(&mut st.screens[i])),
        };
        match flag.as_str() {
            "-w" | "--window" => st.windows.push(required!()),
            "-r" | "--screen-root" => {
                st.screens.push(Screen { name: Some(required!()), ..Default::default() });
                last = Last::Screens(vec![st.screens.len() - 1]);
            }
            "--screen-span" => {
                let v = required!();
                let names: Vec<&str> = v.split(',').filter(|n| !n.is_empty()).collect();
                if names.len() < 2 {
                    return Err("--screen-span needs at least two comma-separated screen names".into());
                }
                let group = st.screens.iter().filter_map(|s| s.group).max().map_or(0, |g| g + 1);
                let mut ix = vec![];
                for n in names {
                    if st.screens.iter().any(|s| s.name.as_deref() == Some(n)) {
                        return Err(format!("--screen-span: screen {n:?} is already configured"));
                    }
                    st.screens.push(Screen { name: Some(n.to_string()), group: Some(group), ..Default::default() });
                    ix.push(st.screens.len() - 1);
                }
                last = Last::Screens(ix);
            }
            "-b" | "--bg" => {
                let v = required!();
                current(&mut st, &last, &mut |s| s.bg = Some(v.clone()));
            }
            "--playlist" => {
                let v = required!();
                current(&mut st, &last, &mut |s| s.playlist = Some(v.clone()));
            }
            "--scaling" => {
                let v = required!();
                if !SCALINGS.contains(&v.as_str()) {
                    return Err(format!("--scaling: unknown mode {v:?} ({})", SCALINGS.join(", ")));
                }
                current(&mut st, &last, &mut |s| s.scaling = Some(v.clone()));
            }
            "--clamp" => {
                let v = required!();
                if !CLAMPS.contains(&v.as_str()) {
                    return Err(format!("--clamp: unknown mode {v:?} ({})", CLAMPS.join(", ")));
                }
                current(&mut st, &last, &mut |s| s.clamp = Some(v.clone()));
            }
            "--layer" => {
                if let Some(v) = optional!() {
                    v.parse::<we_output::LayerKind>()?;
                    st.layer = v;
                }
            }
            "-f" | "--fps" => {
                if let Some(v) = optional!() {
                    st.fps = num!(v, f32);
                }
            }
            "--hwdec" => st.hwdec = Some(required!()),
            "--no-fullscreen-pause" => st.no_fullscreen_pause = true,
            "--no-unload-on-pause" => st.no_unload_on_pause = true,
            "--fullscreen-pause-only-active" => st.fullscreen_pause_only_active = true,
            "--fullscreen-pause-ignore-appid" => st.fullscreen_pause_ignore_appids.push(required!()),
            "-v" | "--volume" => {
                if let Some(v) = optional!() {
                    st.volume = num!(v, u32);
                }
            }
            "-s" | "--silent" => st.silent = true,
            "--noautomute" => st.noautomute = true,
            "--no-audio-processing" => st.no_audio_processing = true,
            "--screenshot" => st.screenshot = optional!().map(PathBuf::from),
            "--screenshot-delay" => {
                if let Some(v) = optional!() {
                    st.screenshot_delay = num!(v, u32);
                }
            }
            "--assets-dir" => st.assets_dir = optional!().map(PathBuf::from),
            "--disable-particles" => st.disable_particles = true,
            "--disable-mouse" => st.disable_mouse = true,
            "--disable-parallax" => st.disable_parallax = true,
            "-l" | "--list-properties" => st.list_properties = true,
            "--property" | "--set-property" => {
                let v = required!();
                let (k, val) = v.split_once('=').ok_or_else(|| format!("{flag}: expected name=value, got {v:?}"))?;
                st.properties.push((k.to_string(), val.to_string()));
            }
            "-z" | "--dump-structure" => st.dump_structure = true,
            "--render-debug" => st.render_debug.push(required!()),
            f if f.starts_with('-') && f.len() > 1 => return Err(format!("unknown option {raw}")),
            _ => {
                if st.default.bg.is_some() {
                    return Err(format!("unexpected extra argument {raw:?}"));
                }
                st.default.bg = Some(raw);
            }
        }
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Upstream, String> {
        parse(s.split_whitespace().map(String::from))
    }

    #[test]
    fn the_daemon_command_line() {
        let s = p("--screen-root DP-4 --bg /w/123 --assets-dir /a --fps 24 --volume 0").unwrap();
        assert_eq!(s.screens.len(), 1);
        assert_eq!(s.screens[0].name.as_deref(), Some("DP-4"));
        assert_eq!(s.screens[0].bg.as_deref(), Some("/w/123"));
        assert_eq!((s.fps, s.volume), (24.0, 0));
        assert_eq!(s.assets_dir, Some("/a".into()));
        assert_eq!(s.layer, "bottom");
    }

    #[test]
    fn settings_apply_to_the_previous_screen() {
        let s = p("--screen-root A --bg 1 --scaling fill --screen-root B --bg 2 --clamp border").unwrap();
        assert_eq!(s.screens[0].scaling.as_deref(), Some("fill"));
        assert_eq!(s.screens[1].scaling, None);
        assert_eq!(s.screens[1].clamp.as_deref(), Some("border"));
        assert_eq!(s.screens[1].bg.as_deref(), Some("2"));
    }

    #[test]
    fn positional_is_the_default_background() {
        let s = p("--screen-root A --screen-root B 42").unwrap();
        assert_eq!(s.default.bg.as_deref(), Some("42"));
        assert!(s.screens.iter().all(|x| x.bg.is_none()));
        assert!(p("1 2").is_err());
    }

    #[test]
    fn playlists_apply_to_the_current_screen() {
        let s = p("--playlist all --screen-root A --playlist day --screen-root B").unwrap();
        assert_eq!(s.default.playlist.as_deref(), Some("all"));
        assert_eq!(s.screens[0].playlist.as_deref(), Some("day"));
        assert_eq!(s.screens[1].playlist, None);
    }

    #[test]
    fn span_settings_reach_every_member() {
        let s = p("--screen-span A,B --bg 7 --scaling stretch").unwrap();
        assert_eq!(s.screens.len(), 2);
        assert!(s.screens.iter().all(|x| x.group == Some(0) && x.bg.as_deref() == Some("7") && x.scaling.as_deref() == Some("stretch")));
        // a second span is its own group, and a plain screen is in none
        let s = p("--screen-span A,B --bg 7 --screen-span C,D --bg 8 --screen-root E --bg 9").unwrap();
        let groups: Vec<_> = s.screens.iter().map(|x| x.group).collect();
        assert_eq!(groups, [Some(0), Some(0), Some(1), Some(1), None]);
    }

    #[test]
    fn a_span_needs_two_distinct_screens() {
        assert!(p("--screen-span A --bg 7").is_err());
        assert!(p("--screen-root A --screen-span A,B --bg 7").is_err());
    }

    #[test]
    fn inline_values_and_optional_values() {
        let s = p("--fps=60 --layer --volume --screenshot out.png --screenshot-delay 9 1").unwrap();
        assert_eq!((s.fps, s.layer.as_str(), s.volume), (60.0, "bottom", 15));
        assert_eq!((s.screenshot, s.screenshot_delay), (Some("out.png".into()), 9));
        assert_eq!(s.default.bg.as_deref(), Some("1"));
    }

    #[test]
    fn pause_and_property_flags() {
        let s = p("--no-fullscreen-pause --no-unload-on-pause --fullscreen-pause-only-active --fullscreen-pause-ignore-appid a --fullscreen-pause-ignore-appid b --set-property k=v --property x=y -s --disable-mouse 5").unwrap();
        assert!(s.no_fullscreen_pause && s.no_unload_on_pause && s.fullscreen_pause_only_active && s.silent && s.disable_mouse);
        assert_eq!(s.fullscreen_pause_ignore_appids, ["a", "b"]);
        assert_eq!(s.properties, [("k".into(), "v".into()), ("x".into(), "y".into())]);
    }

    #[test]
    fn errors() {
        assert!(p("--bogus").is_err());
        assert!(p("--screen-root").is_err());
        assert!(p("--scaling zoom").is_err());
        assert!(p("--layer middle").is_err());
        assert!(p("--set-property novalue").is_err());
        assert!(p("--fps fast").is_err());
    }
}
