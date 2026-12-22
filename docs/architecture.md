# How it works

A Cargo workspace, one crate per job. Dependency versions live only in the root `Cargo.toml`. Where we depart from
[linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine) ("upstream") on purpose, it is listed in
[differences from upstream](differences-from-upstream.md).

## Crates

| Crate | What it does |
|---|---|
| `we-formats` | Reads `.pkg`, `.tex` and `project.json` |
| `we-scene` | Parses scenes, materials, effects and models. Finds files in the project folder, then its `.pkg`, then Steam's `assets/` |
| `we-shader` | Turns Wallpaper Engine's GLSL dialect into SPIR-V, and caches it |
| `we-particles` | Simulates particles on the CPU |
| `we-script` | Runs scene scripts in QuickJS |
| `we-audio` | Plays sounds, records the spectrum, auto-mute (PulseAudio API, so PipeWire too) |
| `we-media` | Now-playing info and covers from MPRIS |
| `we-video` | Decodes video with the `ffmpeg` command |
| `we-gpu` | Vulkan context, offscreen targets, validation message count |
| `we-render` | Plans a scene into passes and draws them, then scales the result to the output |
| `we-output` | Wayland: window or layer surfaces, swapchains, frame pacing, pointer, fullscreen detection |
| `we-cli` | The `linux-wallpaperengine-rs` binary |
| `we-parity` | Test harness: compares us with upstream and with golden images |

`we-render` uses everything above it in the table. `we-output` only knows `we-gpu`; `we-cli` ties the two together.

## Drawing a scene

1. Each image object becomes a list of passes (`plan.rs`).
2. The first pass copies its texture into a private framebuffer. Effects then ping-pong between two of them.
3. The last pass draws the result into the shared scene framebuffer, with the object's position, scale and rotation.
4. The present pass scales the scene to the output and blits it to the swapchain.

* A pass that reads the scene while drawing into it reads a snapshot copy.
* Framebuffers are RGBA8.
* `run` lowers the render scale to fit the output. Screenshots render at the scene's own size.
* `plan::Placement::place` is the only place that computes where an object sits. Use it for both loading and scripts.
* Passes into the scene use the opposite front face to buffer passes, because the scene's y axis is flipped. `cullmode`
  depends on it.
* Text is drawn with fontdue into a texture. Objects share parsed fonts, which are about 10 MB each.

### Shaders

shaderc preprocesses the source with real includes. `we-shader` then rewrites it to Vulkan GLSL and fixes code that only
NVIDIA's GL compiler accepts. The binding layout the renderer relies on is described at the top of
`we-shader/src/lib.rs`.

Compiled shaders are cached in `<cache dir>/linux-wallpaperengine-rs/shaders`, up to 256 MB. Editing a shader or one of
its includes misses the cache. So does editing the compiler, except `truncate.rs`, which is not part of the key: set
`WE_NO_SHADER_CACHE` when working on it.

### Particles

* Simulated on the CPU, uploaded every frame. Sprites are one record per particle; the vertex shader makes the quad.
* A system's `children` become extra plans after their parent. They run on their own, follow its live particles, or
  replay its births and deaths.
* `rope` joins the live particles with a Catmull-Rom spline. `ropetrail` draws one ribbon per particle from its own
  history (`rope.rs`).
* Particle space is upstream's with y mirrored. Formulas ported from there need y negated and spins flipped.
* Turbulence uses our own Perlin noise, eight particles at a time. The SIMD and scalar versions must give identical
  results; a test checks it. `--disable-fast-noise` uses the `noise` crate instead, for comparing with older renders.

### Puppets

Skinned `.mdl` models: `MDLV0021` or `MDLV0023` mesh, `MDLS` skeleton, `MDAT` attachments, `MDLA` animations. The vertex
layout is at the top of `puppet.rs`.

* Matrices in the file are row-major, with the translation in the last row.
* Animation frames are absolute local poses. An additive layer adds `blend * (frame - bind)`.
* Skinning runs on the CPU: `world_anim * inverse(world_bind)`.
* A child with an `attachment` has its origin measured from that point and follows the bone.

### Scripts

Scripts drive an object's `origin`, `scale`, `angles`, `visible`, `alpha` and `color`, and effect constants. All of a
scene's scripts share one QuickJS context. Every frame the host copies the layers in, runs the scripts and applies what
changed.

* Script coordinates are y-up.
* What a script returns for a shader constant is converted to the constant's own type.
* Effects that scripts can hide get a pass list for every on/off combination, so at most eight per image.
* `localStorage` is one JSON file per wallpaper, written at most every two seconds and on exit.

### Parallax

The smoothed pointer moves each layer by `(depth + amount) * offset * scene width`. Particle depth is at least 0.65.
Without pointer input nothing moves, so screenshots have no parallax.

### Video

A video becomes a scene with one image, textured with `_video` (`we-render/src/video.rs`), so scaling and clamping work
as usual. `ffmpeg` loops the file and writes RGBA frames to a pipe; a thread keeps the newest. Loading waits up to ten
seconds for the first frame, so the wallpaper doesn't start black. Dropping the renderer stops ffmpeg.

## Sound and media

Audio threads start when first needed:

* **Player:** mixes all sounds to 44.1 kHz stereo. Files are decoded as they play and read from the `.pkg` on demand.
* **Capture:** records the default output's monitor while a shader or script wants the spectrum. 1024-point FFT per
  channel, 64 bands.
* **Detector:** looks for other applications playing sound, for auto-mute. Our own streams are skipped by process id.

A sound plays only while an output holds a lease on its wallpaper. Covered and unplugged outputs give theirs back. After
a reload, a sound whose file is unchanged keeps its position.

`we-media` starts when a script defines a `media...Changed` callback or a shader samples `$mediaThumbnail`. It rereads
the players on D-Bus signals, and once a second while a track plays. `http(s)` covers are downloaded with `ureq` (16 MB
limit) and `ring`, because the default AWS-LC is slow to compile. Don't switch to `attohttpc`: version 0.32 with `ring`
rejects every certificate.

To try them by hand:

```bash
cargo run -p we-audio --example probe -- file.mp3
dbus-run-session cargo run -p we-media --example probe   # mock_player is a stand-in player
```

## Showing wallpapers

`upstream.rs` parses upstream's command line, where order matters. `show.rs` loads each wallpaper once and builds a
renderer per output. One thread runs the event loop for all monitors.

* **Unplugging:** the compositor closes the surface, or Vulkan reports `ERROR_SURFACE_LOST_KHR` first. Handle both. We
  retry once a second until the output is back. The Wayland socket can be full meanwhile; that is not an error.
* **Pausing:** an output under a fullscreen window stops drawing, its clock stops and its renderer is dropped
  (`--no-unload-on-pause` keeps it). Once nothing is allocated the memory allocator is replaced too, or its empty
  blocks (about 320 MiB) would stay reserved.
* **Spanning:** the outputs of a `--screen-span` share one renderer and one canvas, as big as their bounding box. The
  first one owns the playlist and properties. They reload together.
* **Properties:** `set-property` writes `<config dir>/linux-wallpaperengine-rs/properties/<id>.json`, checked once a
  second. A change rebuilds the whole renderer, since properties can change shaders and passes. The command line wins
  over the file.
* **Playlists:** each output has its own rotation and counts only the time it was drawn. Only `timer` mode rotates.

## Memory

This runs all day, so memory matters as much as frame time.

* **Vulkan drivers:** every installed driver costs memory. The first run stores the GPU vendor in
  `<cache dir>/linux-wallpaperengine-rs/gpu` and later runs load only its driver. If that fails, the file is deleted and
  the program restarts with all drivers. It stays off if you set one of the loader's own driver variables.
* **Descriptor pools:** they start at 256 sets and grow on demand, because the NVIDIA driver reserves memory for every
  declared set.
* **malloc:** `main` pins `M_MMAP_THRESHOLD`. Otherwise decoded textures fragment the heap and the memory never goes
  back.

## Testing

* `cargo test`: unit tests, plus corpus tests that skip without Steam content.
* `we-parity structure`: our scene parser against upstream's `--dump-structure`. Must be identical.
* `we-parity render-compare --baseline target/parity/golden --min-ssim 0.999`: renders against golden images. Where
  upstream is wrong, the golden wins.
* `we-parity bless <ids>`: makes the current renders golden, after a person has looked at them.
* `we-parity bench`: CPU, RSS and GPU use against upstream.

Goldens are built from your own Wallpaper Engine install and never committed.

`structure`, `baseline` and `bench` run `linux-wallpaperengine` from your `PATH`. If this project is installed under
that name they stop with an error; pass a real upstream build with `--upstream-bin`.

Install the Vulkan validation layers. `screenshot` always uses them, `run` only with `--validate`. The count must be
zero.

## Debug environment variables

"Upstream-style" means the command line without a subcommand.

| Variable | Effect |
|---|---|
| `WE_DEBUG_TIMING` | CPU time per frame phase |
| `WE_DEBUG_GPU` | GPU time per pass |
| `WE_DEBUG_VALIDATION` | Print the validation messages. Also turns the layer on for upstream-style commands |
| `WE_DEBUG_BENCH_FRAMES=<n>` | `screenshot`: render n frames without validation, print CPU ms per frame |
| `WE_DEBUG_VIDEO_WAIT=<s>` | `screenshot`: let a video play this long first, print decoder counters |
| `WE_DEBUG_DURATION=<s>` | Exit an upstream-style command after this long |
| `WE_DEBUG_MEM` | Heap statistics after loading |
| `WE_DEBUG_MAX_PASS=<n>` | Draw at most n passes per image |
| `WE_DEBUG_NO_REFRACT` | Particles without refraction |
| `WE_DEBUG_NO_CHILDREN` | No child particle systems |
| `WE_DEBUG_OPS` | Time each particle operator |
| `WE_DEBUG_POINTER` | Log pointer events |
| `WE_DEBUG_TOPLEVELS` | Log foreign-toplevel events |
| `WE_DEBUG_GLOBALS` | `outputs`: list the compositor's globals |
| `WE_DEBUG_FULLSCREEN` | Open the window fullscreen, to test pausing |
| `WE_DEBUG_AUDIO` | Print the spectrum peak every second |
| `WE_AUDIO_MONITOR=<source>` | Record another source |
| `WE_DUMP_GLSL=<shader>` | Print a shader's generated GLSL (skips the cache) |
| `WE_NO_SHADER_CACHE` | Compile every shader |
| `WE_NO_GPU_FILTER` | Load all Vulkan drivers |
| `WE_GPU=<name>` | Pick a GPU by part of its name |
| `WE_CONFIG=<path>` | Another Wallpaper Engine `config.json` |
| `WE_SYNTH_DUMP=<png>`, `SYNTH_SCALE=<n>` | Synthetic render tests: save the last image, force a render scale |
