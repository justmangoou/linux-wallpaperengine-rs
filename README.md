# linux-wallpaperengine-rs

> [!IMPORTANT]
> **Try [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine) first.** It's the original and better
> tested. This is a learning project.

This is a rewrite of it in Rust and Vulkan. [Almamu](https://github.com/Almamu) and the upstream contributors reverse
engineered Wallpaper Engine's file formats and rendering; all credit for that is theirs.

Play [Wallpaper Engine](https://store.steampowered.com/app/431960/) scene and video wallpapers on Wayland, in a window
or as your desktop background. No Wallpaper Engine content is included in this repository.

## Features

* Scene and video wallpapers
* Effects, particles, text, puppets, scripts and mouse parallax
* Sound, audio visualisers and auto-mute
* Multiple monitors and screen spanning
* Playlists and live property changes
* Media cover art (MPRIS)
* Pauses behind fullscreen windows

## Requirements

* Wayland (background mode needs `wlr-layer-shell`, which GNOME lacks)
* A GPU with Vulkan 1.3; there is no OpenGL fallback (check with `vulkaninfo --summary`)
* Wallpaper Engine installed through Steam
* PulseAudio or PipeWire, for sound
* `ffmpeg` and `ffprobe`, for video wallpapers

## Installation

### Arch Linux

```bash
git clone https://github.com/justmangoou/linux-wallpaperengine-rs
cd linux-wallpaperengine-rs/packaging/aur
makepkg -si
```

The package takes the original's place: it also installs a `linux-wallpaperengine` command, and you can't have both
packages installed.

### From source

Install the build dependencies:

| Distribution | Packages |
|---|---|
| Arch | `rust cmake pkgconf shaderc vulkan-icd-loader libpulse wayland` |
| Debian / Ubuntu | `g++ libshaderc-dev libvulkan-dev libpulse-dev libwayland-dev pkg-config cmake` |
| Fedora | `cargo cmake pkgconf-pkg-config libshaderc-devel vulkan-loader-devel pulseaudio-libs-devel wayland-devel` |

You also need Rust 1.90 or newer. If your distribution's is older, use [rustup](https://rustup.rs).

Then build:

```bash
git clone https://github.com/justmangoou/linux-wallpaperengine-rs
cd linux-wallpaperengine-rs
cargo build --release
```

The program is `target/release/linux-wallpaperengine-rs`; copy it to a folder in your `PATH`.

## Usage

Name a wallpaper by its workshop id (the number in its Steam workshop URL) or by its folder.

```bash
linux-wallpaperengine-rs run 1234567890                      # in a window
linux-wallpaperengine-rs --screen-root DP-1 --bg 1234567890  # as the background of a monitor
linux-wallpaperengine-rs outputs                             # list your monitors
linux-wallpaperengine-rs set-property 1234567890 snow=false  # save a wallpaper's property
```

To start it at login, add the background command to your compositor's config, for example in Sway:

```
exec linux-wallpaperengine-rs --screen-root DP-1 --bg 1234567890
```

Multiple monitors, as in the original:

```bash
linux-wallpaperengine-rs --screen-root DP-1 --bg 1234567890 --screen-root HDMI-A-1 --bg 2345678901  # one each
linux-wallpaperengine-rs --screen-span DP-1,HDMI-A-1 --bg 1234567890  # one across both
```

### Options

These follow the original's command line. `run --help` lists the options of `run`.

| Option | What it does |
|---|---|
| `--screen-root <output>` | Show the wallpaper on this monitor as the desktop background. Can be repeated |
| `--screen-span <a,b,...>` | Show one wallpaper across several monitors, arranged as the compositor places them |
| `--bg <id or path>` | The wallpaper for the preceding `--screen-root` or `--screen-span` |
| `--scaling default\|fill\|fit\|stretch` | How the scene is fitted to the monitor. `default` keeps the aspect ratio; a scene wider than the monitor is cropped at the sides |
| `--clamp clamp\|border\|repeat` | What shows outside the scene when it doesn't cover the whole monitor |
| `--layer background\|bottom\|top\|overlay` | The layer-shell layer (default `bottom`) |
| `--fps <n>` | Frame rate limit (default 30) |
| `--volume <0-128>` | Volume of the wallpaper's sounds (default 15) |
| `--silent` | No sound |
| `--noautomute` | Keep playing when other applications make sound |
| `--no-audio-processing` | Don't analyse the audio for shaders and scripts |
| `--disable-mouse` / `--disable-parallax` | Ignore the pointer / turn parallax off |
| `--disable-particles` | Leave particles out |
| `--playlist <name>` | Rotate through the playlist of that name from Wallpaper Engine's `config.json` |
| `--set-property name=value` | Set a user property for this run |
| `--list-properties` | Print the properties of a wallpaper |
| `--assets-dir <path>` | Wallpaper Engine's `assets` folder, if it isn't found by itself |
| `--no-fullscreen-pause` | Keep drawing under fullscreen windows |
| `--no-unload-on-pause` | Keep the GPU memory of a paused monitor |
| `--fullscreen-pause-only-active` | Only pause for the fullscreen window that has focus |
| `--fullscreen-pause-ignore-appid <id>` | Don't pause for fullscreen windows of this application |
| `--screenshot <file>` | Render one frame to a file and quit (`--screenshot-delay <frames>` waits first) |
| `--disable-fast-noise` | Use the original particle noise, which needs about twice the CPU in scenes with many particles |
| `--hwdec <name>` | Hardware decoding for video wallpapers, handed to ffmpeg as `-hwaccel` (default `auto`; `no` decodes in software) |
| `--window <XxYxWxH>` | Size of the window when no monitor is named (the position is ignored) |
| `--render-debug <value>` | Leave out parts of a scene: `base-only`, `object=<id>`, `skip-object=<id>`, `skip-effect=<id>` |

## Troubleshooting

* **Doesn't start:** check that `vulkaninfo --summary` lists a device with Vulkan 1.3. With two GPUs,
  set `WE_GPU=nvidia` (part of the GPU's name) to pick one.
* **Wallpaper not found:** only the usual Steam folders are searched (native, Flatpak, Snap). For a library elsewhere,
  give the wallpaper's folder instead of its id, and Wallpaper Engine's `assets` folder with `--assets-dir`.
* **Black or half-drawn wallpaper:** run with `RUST_LOG=warn` and look for shader or texture messages.
* **No sound:** check that PulseAudio or PipeWire is running. The default volume is low (15 of 128).

Still stuck? [Open an issue](https://github.com/justmangoou/linux-wallpaperengine-rs/issues) with your compositor, GPU,
the wallpaper's id and the `RUST_LOG=warn` output.

## What is left

* X11
* Web wallpapers
* Audio-reactive particles
* Finding Steam libraries on other drives
* Checking rope particles, `vortex`, child systems and puppet attachments against real Wallpaper Engine

## Development

See [AGENTS.md](AGENTS.md) for the rules and commands, [docs/architecture.md](docs/architecture.md) for how it works and
[docs/differences-from-upstream.md](docs/differences-from-upstream.md) for where it differs from the original.

## License

[GPL-3.0-only](LICENSE), as a derivative work of [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine)
(© Almamu and contributors). "Wallpaper Engine" is a trademark of its owners; this project is not affiliated with or
endorsed by them or Valve.
