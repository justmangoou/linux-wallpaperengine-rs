# How it works

This is a Cargo workspace. Each crate in `crates/` does one job, and all dependency versions are declared once, in
the root `Cargo.toml`. The design follows [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine)
closely where it has to, because Wallpaper Engine's file formats only make sense in the model they were made for.
Where upstream gets something wrong, we do it differently; the README lists those places.

## The crates

```
we-formats ─┐
            ├─ we-scene ─┐
we-shader ──┤            │
we-particles┤            ├─ we-render ─┐
we-script ──┤            │             ├─ we-cli (linux-wallpaperengine-rs)
we-audio ───┤            │             │
we-media ───┤            │      we-output (Wayland + swapchain)
we-gpu ──────────────────┘
we-parity   (test harness, only depends on we-formats / we-scene)
```

| Crate | What it does |
|---|---|
| `we-formats` | Reads `.pkg` archives, `.tex` textures and `project.json`. |
| `we-scene` | Parses scenes, objects, materials, effects and models. Resolves files through project directory, then `.pkg`, then Steam's `assets/`. Holds the user-property bindings. |
| `we-shader` | Turns Wallpaper Engine's HLSL-flavoured GLSL into SPIR-V with shaderc and reflects its uniforms and samplers. |
| `we-particles` | Simulates particles on the CPU: emitters, initializers, operators, control points, turbulence. |
| `we-script` | Hosts QuickJS. Runs the scripts attached to a scene's properties. |
| `we-audio` | Plays scene sounds and records the system audio for spectrum effects, through PulseAudio (PipeWire serves the same API). |
| `we-media` | Reads now-playing information and cover art from MPRIS players. |
| `we-video` | Decodes a video file to RGBA frames with the `ffmpeg` command line tool. |
| `we-gpu` | Creates the Vulkan 1.3 context and offscreen targets, and counts validation messages. |
| `we-render` | Plans a scene into render passes and draws them. Also does the final scaling onto the output. |
| `we-output` | Owns the Wayland side: a window or one layer-shell surface per monitor, swapchains, frame pacing, pointer input and fullscreen detection. |
| `we-cli` | The `linux-wallpaperengine-rs` binary. |
| `we-parity` | Compares us against upstream: screenshots, SSIM, structure dumps, resource benchmarks and golden images. |

## Drawing a scene

Every image object in a scene becomes a list of passes. The first pass copies the object's texture into a private
framebuffer. Each effect then reads one framebuffer and writes the other, back and forth, and the last pass draws
the result into the shared scene framebuffer with the object's position, scale and rotation. A pass that needs to
read the scene while also writing to it gets a snapshot copy to read from. The scene framebuffer is not shown
directly. A final present pass scales it to the output and blits it to the swapchain. The default scaling is upstream's, except
that a scene wider than the output is cropped at the sides (as `fill`) where upstream fits its width and fills the
bands above and below with streaks of the edge rows.

All of these framebuffers are RGBA8. `run` picks a render scale that matches the output, so a small monitor does not
pay for a large scene. Screenshots render at the scene's own resolution.

Where an object sits is worked out in one place, `plan::Placement::place`. The planner calls it at load time, and
the renderer calls it again whenever a script moves something.

Text objects are rasterised with fontdue into a texture that the object's script can rewrite. A font file is parsed
once and shared between text objects, because parsing it cost about 10 MB per object.

### Shaders

Wallpaper Engine shaders are written in a dialect of GLSL with HLSL habits. `we-shader` runs them through a real
preprocessor (shaderc in preprocess-only mode, with a callback for includes) and then rewrites the dialect into
something Vulkan accepts: `attribute` and `varying` get explicit locations, `gl_FragColor` becomes a declared
output, and a `vec2` varying that the other stage declares as `vec4` is made to match. A set of lenient fixes covers
idioms that NVIDIA's GL compiler tolerates but a strict one does not. If the fragment shader reads a varying the
vertex shader never writes, we declare it so the interfaces still line up.

Compiling is slow, so results are cached on disk. A cache entry is keyed by the compiler's own sources, the shader
name and its combo defines, and it remembers a hash of every file the compile read, includes too. Editing a shader
therefore misses the cache. Failed compiles are never stored, and the cache is trimmed to 256 MB. Lofi Cafe starts in
0.6 s with a warm cache instead of 11.7 s, and the process is about 48 MB smaller because the SPIR-V is dropped once the
Vulkan modules exist. `WE_NO_SHADER_CACHE` switches the cache off.

### Particles

The simulation runs on the CPU and the result is uploaded every frame. Most particle systems draw sprites, and for
those we upload one small record per particle and let the vertex shader expand it into a quad from
`gl_VertexIndex`. That writes about 4.5 times less data to mapped memory than sending four full vertices. A frame
shorter than 50 ms advances the simulation in a single step.

A particle file can list `children`. Each one becomes an extra plan right after its parent. The parent records where
and when particles are born and die, and a child either replays those events inside its own time window or follows
the parent's live particles around. A child whose parent is skipped is skipped too.

Rope particles (`we-render/src/rope.rs`) are different. The live particles, which the simulation keeps in spawn
order, are joined by a Catmull-Rom spline into one ribbon, with four full vertices per piece. `ropetrail` is the same ribbon, but one per particle and made of that particle's own
history: the system files a snapshot of every live particle's position each `length / segments` seconds (per simulation
step, so a catch-up after a stall still gets a proper history), keeps `segments` of them, and the newest segment, which
runs from the particle to its latest snapshot, is only as long as the time since that snapshot (`g_RenderVar0.z`). The
shader's `TRAILRENDERER` branch takes it from there. What `length` and `segments` mean exactly is read from the
shader's inputs, not from a reference. The `vortex` operator uses upstream's formula. Our particle space is upstream's
with y mirrored, so the offset and axis have their y negated and the spin is flipped, which keeps the rotation the
same on screen.

Curl-noise turbulence uses our own Perlin noise with an analytic gradient, which takes three noise evaluations per
curl. It replaced the `noise` crate's Perlin with central differences (twelve evaluations), which is about three
times slower: on a scene whose largest system has up to 25,000 particles, the frame's CPU time dropped from 8.2 ms to
4.5 ms. The two give different values, so individual particles take different paths, but the motion looks the same.
`--disable-fast-noise` brings the old noise back, for comparing against renders made with it.

The fast noise is evaluated for eight particles at once with SIMD (the `wide` crate). Every step is the same float
operation in the same order as the one-at-a-time version, so the results are identical bit for bit (a test checks
this); only the permutation-table lookups are still done one lane at a time. On the same scene it brought the frame
down from 4.5 ms to 2.6 ms. The build targets plain x86-64 (SSE2), so it is four lanes wide in practice.

### Puppets

Skinned models use the `.mdl` format: `MDLV0021` or `MDLV0023` for the mesh, `MDLS` for the skeleton, `MDAT` for
attachments and `MDLA` for animations. A vertex is 80 bytes: position, normal, tangent, four bone indices, four bone
weights and a UV. Matrices are row-major with the translation in the last row.

Animation tracks store absolute local poses at the animation's frame rate. When several animation layers are active
they combine with the bind pose, and an additive layer adds `blend × (frame − bind)`. Skinning is done on the CPU as
`world_anim × inverse(world_bind)`. A child object with an `attachment` has its origin measured from that attachment point (the `MDAT` entry's local
matrix in the bone's bind pose), then follows the skin matrix of the bone. Pipelines that draw into the scene use the
opposite front face to buffer-to-buffer ones, because the scene's y axis runs the other way; this is what `cullmode`
needs to keep the authored side visible.

### Scripts

Scripts can drive an object's `origin`, `scale`, `angles`, `visible`, `alpha` and `color`. Each one is an ES module
that may export `init`, `update(value)`, `applyUserProperties` and the cursor handlers. Once per frame the host
mirrors the layers into JavaScript, runs the scripts and applies whatever changed. Scene coordinates are y-up, and the
cursor is mapped through the present scaling so it lands on the right spot of the scene.

`localStorage` is saved per wallpaper as JSON. It is loaded before scripts start, written atomically at most every two
seconds, and written once more when the wallpaper is dropped.

An effect whose `visible` is driven by a script can be switched on and off at run time, whether it is a plain effect
or has FBOs and targets. For these the planner builds a pass list for every combination of such effects (up to eight
per image) and the renderer swaps between the lists; the FBOs of all of them are kept, and the combinations share their
pipelines. A hidden effect then costs nothing. Such effects, and effects with scripts on their constants, show up to scripts as
layers of their own. A constant with an `animation` (keyframes with Hermite interpolation) is played through
`thisObject.getAnimation()`.

A script on a shader constant (a clock dial, an audio band, a toggle read from a user property) gets the constant's
authored value, and `update(value)` runs every frame. What it returns is kept per (effect, constant) and replaces the
constant's value, in the constant's own type, when the pass is drawn; only changed values cross from JavaScript.
`engine.userProperties` holds the current user properties and is refreshed on every live change.

### Parallax

The pointer position is mapped into scene space through the present window and smoothed with `1 - exp(-dt/delay)`.
The result moves each screen-space image and particle layer by `(depth + amount) * offset * scene width`. Particle
depth is pushed out to at least 0.65. Offsets, depth and the pointer mapping match upstream; the smoothing differs, and
an image is held back so that it never uncovers a scene edge it covered before (`Parallax::offset_within_scene`; a
background that exactly fills the scene doesn't move along that axis). See the README. Without pointer input the offset
is zero, so screenshots never include parallax.

## Video wallpapers

A video wallpaper becomes a scene: the renderer writes a one-image scene, material and model into the in-memory part of
the file system (`we-render/src/video.rs`), as big as the video and with the image covering it, textured with `_video`.
Present scaling, clamp modes and the rest then work as for any scene. `we-video` starts `ffmpeg` (`-re`, looping, no
audio, `scale` to what the output needs, never above the video's own size, raw RGBA on a pipe) and a thread keeps the
newest frame; each `render_frame` uploads it if a new one came. The first frame is waited for (up to ten seconds) while
the renderer is built, so the wallpaper never starts black. A paused or unloaded output drops its renderer and with it
ffmpeg, so a covered monitor costs nothing. `--hwdec` goes to ffmpeg as `-hwaccel` (`auto` by default).

## Sound and media

`we-audio` starts three threads, each only when something needs it. A wallpaper with no sounds and no audio effects
runs no audio threads at all.

The **player** mixes every scene sound into one 44.1 kHz stereo stream. It decodes with symphonia as it plays, so a
file is never held in memory whole, and the bytes are read from the `.pkg` on demand. A different sample rate is
resampled with `rubato`; a looping sound is fed to the resampler as one endless signal so the loop point stays
seamless. Volume changes ramp over 50 ms. Sounds can loop, or play at random with a wait between `mintime` and
`maxtime`. The stream is open only while something is audible. A sound plays only while an output holds a lease on its
wallpaper, and `show.rs` gives the lease back when that output is covered, unplugged or rebuilt. A rebuild hands the
same file range to the new renderer, so a matching sound keeps its position and only changes volume. Scripts reach
sound objects through `thisScene.getLayer(name)` with `play()`, `pause()`, `stop()`, `isPlaying()` and `volume`. Their
commands reach the mixer after each script tick.

The **capture** thread records the default output's monitor, but only while a shader (`g_AudioSpectrum16/32/64`) or a
script (`engine.registerAudioBuffers`) asks for it. It runs a 1024-point FFT with a Hann window per channel and keeps
64 bands, shaped like upstream's. Readers smooth the bands at a bounded speed. If the default output changes, the
stream follows within two seconds.

The **detector** polls the sound server for other applications' streams that are playing, uncorked and unmuted. When
it finds one, auto-mute fades the master volume to zero. Our own streams are recognised by process id and ignored.

`--volume` uses upstream's 0–128 scale.

`we-media` follows media players over the session bus with `zbus`, which is pure Rust and needs no libdbus. One thread
starts when the first wallpaper wants media. It rereads the players when a signal arrives, then once a second while a
track plays so the position stays current, and rarely otherwise. It prefers a playing player over a paused one, and
publishes state, title, artist, album, position and the cover. A `file://` cover is read from disk. An `http(s)://`
one, which is what Spotify and web players give, is downloaded once per track with `ureq` (8 s timeout, 16 MB limit).
Its TLS uses `ring`, not the default AWS-LC, which takes much longer to compile and adds 2 MB to the program. A
download needs about 2.5 MB of memory. `attohttpc` needs the same, but its version 0.32 with `ring` trusts no
certificate at all, so every https cover fails. Nothing is loaded unless a cover URL is actually
fetched. A wallpaper wants media when a script defines one of the `media…Changed` callbacks or a shader samples
`$mediaThumbnail`. The thumbnail texture is replaced when the cover changes. The first cover has no predecessor, so
the cross-fade simply shows the same picture twice.

To try either crate by hand there are examples: `cargo run -p we-audio --example probe -- file.mp3` plays a file and
prints the spectrum, and `cargo run -p we-media --example probe` shows what the media thread sees, with
`--example mock_player` as a stand-in player. Run the media ones inside `dbus-run-session` so your desktop's own bus
stays out of it.

## Showing wallpapers

`we-cli/src/upstream.rs` parses upstream's command line, where order matters. `show.rs` loads each distinct wallpaper
once and builds a renderer for every target through the `make` callback of `we_output::run`. The event loop polls the
Wayland socket against the next frame deadline of every surface, so a single thread can drive several monitors.

### Monitors coming and going

A surface is created when its connector appears and dropped when the output goes away. That happens either because
the compositor sends `closed`, or because Vulkan reports `ERROR_SURFACE_LOST_KHR` first. While an output has no
surface we look again once a second. If the Wayland socket buffer is full, which happens while the compositor is
busy removing an output, we wait for it instead of failing. We tested this by unplugging an HDMI cable: the
compositor recreated the other output's surface as well, both came back, and CPU use dropped back to idle.

### Pausing

In layer mode, a fullscreen window pauses the outputs it covers. The foreign-toplevel protocol tells us about the
window and which output it is on. A paused surface requests no frames, its scene clock stops, and its renderer is
dropped, unless you pass `--no-unload-on-pause`. Layer surfaces only get pointer events where no window covers the
desktop, since a wallpaper must not steal input from windows. The `bottom` layer receives them on the compositor we
tested.

### Spanning

`--screen-span A,B` puts several outputs in a group, and the first one leads: it owns the playlist and the
properties. The group shares one renderer, which draws the scene once per frame on a canvas as large as the outputs'
bounding box in the compositor's layout (`we_output::span_layout`, in pixels of the densest output). Each output then
presents its own part of that canvas. Because the scaling is decided over the whole canvas, `fit` and `fill` bars
fall where they would on one big monitor. The group rebuilds together, and the renderer is dropped when its last
output is covered or unloaded. Pointer positions get the output's offset added.

### Properties and playlists

`set-property` writes `~/.config/linux-wallpaperengine-rs/properties/<id>.json`. The painter checks that file's
modification time about once a second. When it changes, the wallpaper is loaded again with the merged properties
(file first, command line on top) and a fresh renderer replaces the old one. That takes about 0.3 s on Ephemeral and
Lofi Cafe and 45 ms on Black Cat, and the last frame stays on screen meanwhile. Applying a change in place would mean
re-deriving shader combos, effect lists and pass layouts at run time, which is a lot of machinery to save 0.3 s.

`--playlist <name>` reads Wallpaper Engine's `config.json` (`WE_CONFIG` points elsewhere). Each output has a rotation
that starts at the first item and counts only the time its painter actually ran, so a covered output waits, as
`updateonpause=false` asks. When the delay is up it moves on, skips items that fail to load, and reshuffles on every
wrap in `random` order. Only the `timer` mode rotates, as upstream. The next item is a reload like any other, and it
drops the old project's data and sounds.

`--clamp` sets the sampler address mode of the present pass, which decides what shows outside the scene when `fit`
leaves part of the output uncovered.

## Memory and speed

A wallpaper runs all day, so resident memory matters as much as frame time. Besides the shader cache and the shared
fonts above, three changes made a visible difference.

**Fewer Vulkan drivers.** The Vulkan loader maps every installed driver. On a machine with an NVIDIA and an AMD GPU,
RADV and LLVM alone were about 32 MB of resident pages. The first run therefore enumerates everything and stores the
winning vendor in `<cache dir>/linux-wallpaperengine-rs/gpu`, keyed by the `--gpu` hint and the PCI devices found in
`/sys/class/drm`. Later runs set `VK_LOADER_DRIVERS_SELECT` to that vendor's drivers before Vulkan loads. If that
start-up ever fails, the cache is deleted and the process re-executes itself unrestricted. Nothing is filtered if
you set `VK_LOADER_DRIVERS_SELECT`, `VK_DRIVER_FILES`, `VK_ICD_FILENAMES` or `WE_NO_GPU_FILTER`. Libraries that use
`we-gpu` opt in with `ContextOptions::restrict_drivers`. On Ephemeral this took the process from 281 to 249 MB.

**Smaller descriptor pools.** The pool used to hold 8192 sets. The NVIDIA driver reserves about 900 bytes of host
memory per declared set, so that was 7 MB spent on nothing. Pools now start at 256 sets, and the renderer adds
another only when a frame runs out.

**A pinned malloc threshold.** `main` sets glibc's `M_MMAP_THRESHOLD` so large buffers, such as decoded textures, get
their own mappings. Without it they fragment the main heap, and about 70 MB of freed memory stayed resident for as long
as the wallpaper ran.

The `we-parity bench` command measures CPU, resident memory and GPU memory against upstream in same-size windows. The
README quotes the numbers.

## Testing

`cargo test` runs the unit tests, plus corpus tests that skip themselves when no Steam content is installed.

`we-parity structure` compares our scene parser with upstream's `--dump-structure`. The output must be identical for
every scene.

`we-parity render-compare --baseline target/parity/golden --min-ssim 0.999` checks renders against golden images.
Goldens are images a person looked at and approved with `we-parity bless`. Upstream is only a reference, so where it
is wrong (see the [README](../README.md#differences-from-linux-wallpaperengine)) the golden wins.

`we-parity bench` reports CPU, RSS, GPU memory and SM utilisation for upstream and for us.

`structure`, `baseline` and `bench` run the program called `linux-wallpaperengine` from your `PATH`, or the one given
with `--upstream-bin`. If that name is a link to our own binary (it happens when this project is installed in place of
upstream) they stop with an error instead of comparing us with ourselves; point `--upstream-bin` at a real upstream
build.

Install `vulkan-validation-layers` if you can. Screenshots then run with validation and report how many messages came
out, which should always be zero. `run` enables the layer only with `--validate`. Images are git-ignored, so goldens
are built from your own Wallpaper Engine install.

## Debug environment variables

Debugging aids are environment variables, not command-line flags.

| Variable | Effect |
|---|---|
| `WE_DEBUG_TIMING` | CPU time per frame phase |
| `WE_DEBUG_GPU` | per-pass GPU timestamps |
| `WE_DEBUG_VALIDATION` | print validation messages after a screenshot, enable the layer in `show` |
| `WE_DEBUG_BENCH_FRAMES=<n>` | with `screenshot`: render n frames without validation and print CPU ms per frame |
| `WE_DEBUG_MEM` | heap statistics after a wallpaper loads |
| `WE_DEBUG_VIDEO_WAIT=<s>` | with `screenshot` of a video wallpaper: play this long before the frame is taken, print decoder counters |
| `WE_DEBUG_DURATION=<s>` | seconds before the upstream-style command exits |
| `WE_DEBUG_MAX_PASS`, `WE_DEBUG_NO_REFRACT`, `WE_DEBUG_NO_CHILDREN`, `WE_DEBUG_OPS` | limit or trace what the renderer and particle simulation do |
| `WE_DEBUG_POINTER`, `WE_DEBUG_TOPLEVELS`, `WE_DEBUG_GLOBALS` | log pointer events, foreign-toplevel events, compositor globals (with `outputs`) |
| `WE_DEBUG_FULLSCREEN` | open the window-mode surface fullscreen, handy for testing pause |
| `WE_DEBUG_AUDIO`, `WE_AUDIO_MONITOR=<source>` | print the spectrum peak each second, record another source |
| `WE_DUMP_GLSL=<shader>` | print the generated GLSL (bypasses the shader cache) |
| `WE_NO_SHADER_CACHE` | compile every shader |
| `WE_NO_GPU_FILTER` | load all Vulkan drivers |
| `WE_CONFIG` | path of the Wallpaper Engine `config.json` |
| `WE_SYNTH_DUMP=<png>`, `SYNTH_SCALE` | synthetic tests: save the last image, force a render scale |
