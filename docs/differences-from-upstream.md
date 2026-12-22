# Differences from linux-wallpaperengine

Matching upstream is not a goal. Where it gets something wrong, this project does it differently, and our tests
compare against reference renders that a person has looked at and approved. Everything below was checked against
upstream `r643.a0ddce5` on Wayland with an NVIDIA GPU.

## Rendering
* **Shader front end.** Upstream hoists every `#include` to just before `main()`, outside any `#if`, so the generic
  particle shaders always pull in `common_softblending.h` and fail with `SOFTBLEND_DEPTH_SAMPLER undeclared`. Here the
  shaders go through a real preprocessor (shaderc `-E` with an include callback), so the include stays inside its `#if`.
  Wallpapers that use those shaders show missing objects, washed-out layers or stray artefacts upstream and render as
  authored here.
* **Invalid GLSL.** Some workshop shaders only compile on NVIDIA's lenient GL driver (`bool * float`,
  `float x = texture(...)`, `float2 x = scalar`, `int x = step(...)`, `mix(scalar, vec3, t)`, `INT_MACRO ? a : b`,
  unbalanced `#endif`).
  `we-shader` rewrites these idioms, and declares fragment varyings that the vertex stage never writes.
  It also cuts a too-wide variable passed to a shader's own function (a `vec4` for a `vec2`) to size, as HLSL does.
* **Parallax.** Upstream blends the pointer with `delay * dt` instead of a time constant: with `delay = 0` the camera
  never moves, and with the usual `0.1` it takes about ten seconds to settle. Here the smoothing is
  `1 - exp(-dt / delay)`, and `0` snaps. The offset formula itself is upstream's, with two additions. An image never
  moves far enough to uncover an edge of the scene that it covered before (upstream shows the clear colour as a band
  when the pointer is at the very top or bottom). And the pointer is kept inside the scene: with a very wide scene on a
  16:9 monitor the top and bottom of the screen lie outside it, and parallax would push the whole picture off screen.
* **`depthparallax` effect.** Upstream never sets `g_ParallaxPosition`, so the effect sits fully shifted to a corner.
  Here it rests at the centre; it does not follow the pointer yet.
* **Scaling.** With the default scaling, upstream fits the width of a scene that is wider than the monitor and fills the
  bands above and below by repeating the scene's edge rows, which shows as vertical streaks. Here such a scene is
  cropped at the sides instead, like `--scaling fill`. `fit` still letterboxes, with `--clamp` choosing what fills the bars.
* **Particles.** The object's scale is applied to the particle sprites, as the original game does, so a scaled-up
  emitter makes bigger particles rather than just spreading them further apart.
* **Shader cache.** Compiled SPIR-V is cached on disk, so a wallpaper starts in under a second after the first run
  instead of waiting for every shader to compile again.
* **Resources.** Memory is lower than upstream's on every scene we measured (230-260 MB resident against 260-840 MB
  for the same scene in a same-size window at 30 fps). GPU memory has a floor of about 350 MB here, so the lightest
  scenes use more than upstream and the heavy ones much less. CPU is lower on most scenes. It is higher on scenes with
  many particles (about 10% of a core on the heaviest one we have, against 1.7%), but on those upstream cannot build the
  particle shaders and so simulates none of the particles.
  After the first run the Vulkan loader is told to load only the driver of the GPU that was used (cached under the
  user cache directory), which saves about 30 MB on a machine with two GPUs. `WE_NO_GPU_FILTER=1` turns that off.
  `we-parity bench` measures all of this.
* **`ropetrail`.** Upstream draws it like `rope`: one ribbon through all live particles, with the `TRAILRENDERER`
  combo on; it parses `segments` but never uses it. Here every particle keeps `segments` snapshots of its position, one
  every `length / segments` seconds, and draws a ribbon of its own history, which is what the shader's trail inputs
  describe. Neither has been compared with real Wallpaper Engine; no wallpaper in the test corpus uses it.
* **Child particle systems.** Upstream reads a system's `children` but never simulates them. Here they run, driven by
  their own emitters or by the parent's particles. Not compared with real Wallpaper Engine.
* **Puppet animation and attachments.** Upstream draws a puppet's mesh still. Here its animation layers move it, and
  objects attached to one of its bones follow. Not compared with real Wallpaper Engine.

## Video

Upstream plays video wallpapers through libmpv. This project runs the `ffmpeg` command line tool in a child process
and uploads the frames to a texture of a one-image scene, so a video gets the scaling modes, clamp modes and
properties of any scene. It decodes at the size the output needs rather than at full size. The audio track plays
through the scene sound mixer (so `--volume`, `--silent` and auto-mute apply) as a looping sound that starts with the
picture; the two loop on their own clocks, so they can drift apart slowly over hours, where libmpv keeps them in sync.

## Audio
* **Spectrum.** Upstream feeds `0.35 * log10(power)` straight to shaders, which is negative for quiet input; here it is
  clamped to 0..1. Its 16- and 32-band arrays reuse indices meant for 64 bands; here neighbouring 64-band values are
  averaged. Its smoothing moves 0.3 per frame, so it is slower at low fps; here it is 18 per second. Left and right are
  analysed separately, where upstream duplicates one mono capture.
* **Auto-mute.** Upstream also counts paused (corked) streams of other applications as playing. Only streams that are
  audibly playing count here.
* **Script control of sounds.** Upstream has no `play()` or `stop()` for sound objects, so a script that starts or
  stops a sound layer does nothing. Here it works.
* Audio-driven particle operators (`audioprocessingmode`) are a `TODO` upstream and are not implemented here either.

## Command line, media and playlists
* **Playlists.** Items in a Wallpaper Engine config are Windows paths (`C:\...\431960\<id>\project.json`). Upstream
  only drops the drive letter and flips the slashes, so no item resolves on Linux. Here the directory name (the
  workshop id) is also looked up in the Steam libraries.
* **Media.** Upstream loads only `file://` covers; here `http(s)://` ones (Spotify, web players) are downloaded too.
  Upstream calls all four media callbacks of every script on each update. Here `mediaThumbnailChanged` fires only when
  the cover changes, so pausing a track does not replay a cover transition.
* **Unloading.** Upstream has no unloading: a wallpaper under a fullscreen window stays in memory. Here the monitor's
  renderer is dropped while it is covered, which gives its GPU memory back, and rebuilt on return
  (`--no-unload-on-pause` keeps it). It is not part of upstream.
* **`--screenshot`.** Upstream silently writes nothing for a relative path and keeps running after the file is written.
  Here a relative path works and the process exits.

## Quirks of upstream that only matter when testing

What only affects comparing against upstream (`linux-wallpaperengine` r643.a0ddce5, Wayland, NVIDIA RTX 3080).
Where upstream is wrong, a human-approved golden wins over its output.

| Quirk | Effect on testing |
|---|---|
| Lofi Cafe `2370927443` fails with `SOFTBLEND_DEPTH_SAMPLER undeclared` and `must write to gl_Position`; the first run exits 1 without a PNG, later runs render with an artefact | Not a usable reference: compare with `--render-debug skip-object=<id>` for the broken object, and rely on the golden |
| Several scenes log `must write to gl_Position` or `Failed to setup object N: Vertex info` yet still render | Upstream renders them partially; compare per object with `--render-debug` |
| Preset-only workshop items (no `type`, e.g. `3226676523`, with a `dependency` on another item) cannot be launched ("Project type missing") | The harness skips them |
| `--window XxYxWxH` ignores the position on Wayland and prints a GLEW "No GLX display" warning | Cosmetic |
| `--screenshot` with a relative path writes nothing, and the process keeps running after the file is written | The harness passes absolute paths and kills its own child once the PNG is stable |

### Noise floor

Two separate upstream runs of Spinning Stars OLED (frame 30, 1280x720) differ by SSIM 0.9997, PSNR 58.5 dB, a maximum
channel delta of 41 and 0.03% of pixels over a threshold of 4. Image thresholds for static or low-motion scenes should
sit just below that, never above it.
