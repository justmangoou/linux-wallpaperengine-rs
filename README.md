# linux-wallpaperengine-rs

> **Based on [Almamu/linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine) by [Almamu](https://github.com/Almamu).**
> This is a learning and testing project: a from-scratch rewrite in Rust and Vulkan, checked against the original
> (called "upstream" below). Almamu and the upstream contributors did the hard work of reverse engineering Wallpaper
> Engine's file formats and rendering, and all credit for that is theirs. If you just want live wallpapers on Linux,
> use the original project.

Play [Wallpaper Engine](https://store.steampowered.com/app/431960/) **scene** wallpapers on Wayland, in a window or as
your desktop background (wlr-layer-shell). You need your own copy of Wallpaper Engine on Steam: its assets and the
wallpapers you subscribed to are read from there. No Wallpaper Engine content is included in this repository.

Web wallpapers don't work yet, and there is no X11 support. See [What is left](#what-is-left).

## Features

* Scene wallpapers with multi-pass effects, particles, text, skinned puppets, scripts and mouse parallax, and video
  wallpapers (decoded by `ffmpeg`, which then has to be in `PATH`; the sound plays too).
* One wallpaper per monitor, the same one on several, or one spread across several (`--screen-span`). Monitors can be
  plugged and unplugged while it runs, and playlists work.
* Pauses on a monitor that a fullscreen window covers, and gives that monitor's GPU memory back.
* Scene sounds, spectrum data for shaders and scripts, auto-mute while another application plays sound (PulseAudio or
  PipeWire), and cover art from the current track (MPRIS).
* User properties can be changed while a wallpaper runs (`set-property`).

## Requirements

* A Wayland compositor. Background mode needs `wlr-layer-shell` (Hyprland, Sway, niri, KDE Plasma, COSMIC and others
  have it; GNOME does not, but the window mode works).
* A Vulkan 1.3 driver (Mesa or NVIDIA).
* A PulseAudio or PipeWire (`pipewire-pulse`) server, if you want sound.
* `ffmpeg` (with `ffprobe`) in `PATH`, for video wallpapers.
* Wallpaper Engine installed through Steam.

To build it you also need Rust (stable), `shaderc`, the Vulkan loader and the PulseAudio client library with its
headers. The Vulkan validation layers are optional and only for development.

| Distribution | Packages |
|---|---|
| Arch | `rust shaderc vulkan-icd-loader libpulse wayland` (optional: `vulkan-validation-layers`) |
| Debian / Ubuntu | `cargo libshaderc-dev libvulkan-dev libpulse-dev libwayland-dev pkg-config cmake` |
| Fedora | `cargo cmake pkgconf-pkg-config libshaderc-devel vulkan-loader-devel pulseaudio-libs-devel wayland-devel` |

The package names for other distributions and versions may differ.

### Arch Linux

A `PKGBUILD` lives in [packaging/aur](packaging/aur). It builds the latest source:

```bash
cd packaging/aur
makepkg -si
```

## Getting started

### Where the assets are

Wallpaper Engine's `assets` folder and the wallpapers are found in your Steam libraries, in
`~/.steam/steam`, `~/.local/share/Steam`, the Flatpak (`~/.var/app/com.valvesoftware.Steam/.local/share/Steam`) and
the Snap (`~/snap/steam/common/.local/share/Steam`) locations:

* assets: `steamapps/common/wallpaper_engine/assets`
* wallpapers: `steamapps/workshop/content/431960/<id>`

If yours is somewhere else, give the assets folder with `--assets-dir <path>` and the wallpaper by its directory
instead of its id.

### Build

```bash
cargo build --release
```

The program is `target/release/linux-wallpaperengine-rs`. Below, `lwe` stands for it.

### Run

A wallpaper is named by its workshop id (the number in the Steam workshop URL) or by its directory.

```bash
lwe run 1234567890                          # in a Wayland window
lwe run 1234567890 --mode layer --output DP-1 --fps 30   # as the wallpaper of one monitor
lwe outputs                                 # connector names of your monitors
lwe info 1234567890                         # what is in the project
lwe screenshot 1234567890 out.png --width 1920 --height 1080
```

The command line of upstream also works: when the first argument is not a subcommand, the arguments are read the
way upstream reads them.

```bash
lwe --screen-root DP-1 --bg 1234567890 --fps 24 --volume 0
lwe --screen-root DP-1 --bg 1234567890 --screen-root HDMI-A-1 --bg 2345678901   # one wallpaper per monitor
lwe --screen-root DP-1 --screen-root HDMI-A-1 1234567890                         # the same on both
lwe --screen-span DP-1,HDMI-A-1 --bg 1234567890 --scaling fill                   # one wallpaper across both
```

As in upstream, the order matters: `--bg`, `--scaling`, `--clamp` and `--playlist` apply to the `--screen-root` or
`--screen-span` that came before them. If you name a monitor that isn't connected yet, its wallpaper appears when it is.

### Options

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
| `--disable-fast-noise` | Use the slower particle noise, see below |
| `--hwdec <name>` | Hardware decoding for video wallpapers, handed to ffmpeg as `-hwaccel` (default `auto`; `no` decodes in software) |
| `--render-debug`, `--window` | Accepted for compatibility, no effect |

`lwe run --help` lists the options of the `run` subcommand (`--render-scale`, `--gpu`, `--validate` and so on).

### User properties

```bash
lwe set-property 1234567890                    # list the properties saved for a wallpaper
lwe set-property 1234567890 snow=false bloom=0 # save values; a running wallpaper reloads within about a second
lwe set-property 1234567890 --reset            # forget them
```

Values are kept in `~/.config/linux-wallpaperengine-rs/properties/<id>.json`; `--set-property` on the command line wins
over them. A script's `localStorage` is saved per wallpaper in `~/.local/share/linux-wallpaperengine-rs/localstorage/`.

### Particle noise

Particle turbulence uses a cheaper noise than the first reference images were made with. It roughly halves the CPU
time of scenes with many particles. The particles take slightly different paths, but the motion looks the same.
`--disable-fast-noise` switches back to the slower noise.

### Troubleshooting

* **"no Vulkan device" or a crash at start:** check that `vulkaninfo --summary` lists a device with Vulkan 1.3. On a
  machine with two GPUs, `run --gpu <n>` picks one.
* **The wallpaper isn't found:** run `lwe info <id>`. If it fails, the Steam library is somewhere unusual; pass the
  directory instead of the id, and `--assets-dir`.
* **A black or half-drawn wallpaper:** set `RUST_LOG=warn` and look for shader or texture messages. Run it with
  `WE_DEBUG_VALIDATION=1` and `screenshot` to get Vulkan validation output (needs `vulkan-validation-layers`).
* **No sound:** a PulseAudio or PipeWire server has to be running. `--volume` defaults to 15 of 128.

The environment variables for debugging are listed in [docs/architecture.md](docs/architecture.md).

## What is left

* **Wayland only.** There is no X11 output; upstream has one. Headless commands (`screenshot`, `info`, ...) work anywhere.
* **Web wallpapers.** They need CEF, which is a large dependency of its own (upstream has it; it is a build option
  there). Nothing is drawn for them.
* **Audio-reactive particles.** `audioprocessingmode` is not implemented (upstream has not either): a `vortex` that
  sets it does nothing, and other operators run as if it were not set.
* **Unverified particle features.** The rope and `ropetrail` renderers, the `vortex` operator, child systems and puppet
  attachments have not been compared with real Wallpaper Engine. No wallpaper in the test corpus uses `ropetrail`; only
  a synthetic scene tests it.

## Differences from linux-wallpaperengine

Matching upstream is not a goal: where it gets something wrong, this project does it differently. Rendering (shader
front end, parallax, scaling, particles, caches, resources), audio, playlists, media and the command line are covered in
[docs/differences-from-upstream.md](docs/differences-from-upstream.md), together with the upstream quirks that only
matter when testing against it.

## Development

```bash
cargo fmt --all && cargo clippy --workspace --all-targets   # CI fails on any diff or warning
cargo test                                                   # corpus tests skip without Steam content
cargo run --release -p we-parity -- structure                # scene parser vs upstream's --dump-structure
cargo run --release -p we-parity -- render-compare --baseline target/parity/golden --min-ssim 0.999
cargo run --release -p we-parity -- bench <id>               # CPU / RSS / GPU vs upstream
```

Layout: `crates/` (one crate per concern), `docs/` ([architecture](docs/architecture.md),
[differences from upstream](docs/differences-from-upstream.md)). Contributors and coding agents: see
[AGENTS.md](AGENTS.md).

## License

This program is free software: you can redistribute it and/or modify it under the terms of the
**GNU General Public License, version 3 only** (`GPL-3.0-only`) as published by the Free Software Foundation.
It is distributed WITHOUT ANY WARRANTY; see [LICENSE](LICENSE) for the full text.

* It is a derivative work of [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine)
  (GPL-3.0, © Almamu and contributors), whose source was read to learn the formats and rendering model. That is
  why this project uses the same licence.
* "Wallpaper Engine" is a trademark of Wallpaper Engine Team / Kristjan Skutta Productions. This project is not
  affiliated with or endorsed by them or by Valve. Wallpaper content belongs to its authors and is never
  redistributed here.
* Third-party Rust crates keep their own licences (mostly MIT / Apache-2.0); `cargo tree` lists them.
