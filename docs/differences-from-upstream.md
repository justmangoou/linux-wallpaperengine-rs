# Differences from linux-wallpaperengine

Matching upstream is not a goal. These are the places where we differ on purpose, checked against upstream
`r643.a0ddce5` on Wayland with an NVIDIA GPU.

## Rendering

* **Includes:** upstream moves every `#include` out of its `#if`, which breaks the generic particle shaders
  (`SOFTBLEND_DEPTH_SAMPLER undeclared`). We use a real preprocessor.
* **Invalid GLSL:** some workshop shaders only compile on NVIDIA's GL driver. We fix the common cases, such as
  `bool * float`, `float x = texture(...)`, a `vec4` passed as `vec2`, or a stray `#endif`.
* **Parallax smoothing:** upstream never moves with `delay = 0` and takes about ten seconds to settle with `0.1`. Here
  the delay is a time constant in seconds, and `0` snaps.
* **Parallax edges:** images never move far enough to uncover a scene edge they covered. The pointer is kept inside the
  scene.
* **`depthparallax`:** upstream never sets `g_ParallaxPosition`, so the effect sits in a corner. Here it stays centred;
  it doesn't follow the pointer yet.
* **Default scaling:** upstream fits a scene wider than the monitor and smears its edge rows over the bars. We crop the
  sides, like `fill`.
* **Child particle systems:** upstream parses `children` but never simulates them. We do.\*
* **`ropetrail`:** upstream draws it like `rope` and ignores `segments`. Here each particle trails its own history.\*
* **Puppets:** upstream draws them still. Here they animate, and attached objects follow their bone.\*

\* Not compared with real Wallpaper Engine yet.

## Startup and memory

* Compiled shaders are cached on disk.
* After the first run only the used GPU's Vulkan driver is loaded.
* The renderer of a covered monitor is dropped and rebuilt on return. Upstream keeps it in memory.
* Memory use is lower than upstream's on every scene we measured. GPU memory starts at about 350 MB, so light scenes use
  more than upstream.
* CPU use is lower on most scenes, but higher on ones with many particles. Upstream fails to build those particle
  shaders and simulates nothing.

## Video

* Upstream uses libmpv, we run `ffmpeg`. Frames are decoded at the size the output needs.
* Picture and sound loop separately, so they can drift apart over hours. libmpv keeps them in sync.

## Audio

* **Spectrum:** clamped to 0..1, where upstream goes negative for quiet input. The 16 and 32 band versions average the
  64 bands; upstream reuses the wrong indices. Smoothing doesn't depend on the frame rate. Left and right are separate;
  upstream copies one mono capture.
* **Auto-mute:** paused streams don't count as playing.
* **Scripts:** `play()` and `stop()` work on sound objects. Upstream has neither.

## Playlists, media and command line

* **Playlists:** items are Windows paths, which upstream can't find on Linux. We look up the workshop id in the Steam
  libraries.
* **Covers:** upstream loads only `file://`. We also download `http(s)://` ones (Spotify, web players).
* **Media callbacks:** upstream calls all four on every update. Here `mediaThumbnailChanged` runs only when the cover
  changes, so pausing doesn't replay the transition.
* **`--screenshot`:** relative paths work, and the program exits when done. Upstream writes nothing for a relative path
  and keeps running.

## Upstream quirks that only matter for testing

* Lofi Cafe (`2370927443`) is no use as a reference. The first run exits with 1 and no PNG, later ones have an artefact.
  Rely on the golden, or leave out the broken object with `--render-debug skip-object=<id>`.
* Scenes that log `must write to gl_Position` or `Failed to setup object N: Vertex info` are only partly drawn. Compare
  them per object with `--render-debug`.
* Presets (items with a `dependency` and no `type`, e.g. `3226676523`) don't start. The harness skips them.
* `--window XxYxWxH` ignores the position on Wayland and prints a harmless GLEW warning.
* `--screenshot` needs an absolute path and never exits. The harness kills its own child once the PNG is complete.
* Two upstream runs of the same scene are not identical: Spinning Stars OLED gave SSIM 0.9997 and PSNR 58.5 dB (frame
  30, 1280x720). Keep thresholds just below that.
