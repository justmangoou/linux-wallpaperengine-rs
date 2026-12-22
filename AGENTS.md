# AGENTS.md

Guidance for coding agents and contributors. Read [docs/architecture.md](docs/architecture.md) first.

## Project
Rust + Vulkan rewrite of [Almamu/linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine)
(C++/OpenGL). Educational/testing project. **Matching upstream is not a goal**: where upstream is wrong, improve on it
and list the difference in `docs/differences-from-upstream.md`, which also holds the quirks that only affect testing.

## Rules that must not be broken
- Licence stays `GPL-3.0-only`; the README must keep the credit to upstream and its author (Almamu) at the top.
- No Wallpaper Engine content in the repo: `*.png` is git-ignored (goldens are built locally from a Steam
  install), never commit assets.
- Do not touch, kill or restart processes you did not start (the user's own wallpaper daemon in particular).
  Stop only your own children, by PID.
- No `sudo`, no system package installs; mention what the user needs to install instead.
- Never put personal data (names, emails, paths with usernames) into code, docs or external requests.

## Layout
- `crates/<name>` — one crate per concern; dependencies and the version are declared **only** in the root
  `Cargo.toml` (`x.workspace = true` in crates). Prefer an existing crate over hand-rolled code.
- Version scheme is major.minor: patch stays `0`, bump the minor per release (`0.1.0`, `0.2.0`, ...).
- `docs/` — architecture and differences from upstream. What is left lives in the README ("What is left"); keep it current,
  and do not keep progress logs, the code and tests are the record.

## Commands
```bash
cargo build --release
cargo fmt --all && cargo clippy --workspace --all-targets   # CI fails on any diff or warning
cargo test                                   # corpus tests skip without Steam content
target/release/we-parity structure           # must stay IDENTICAL for every scene
target/release/we-parity render-compare --baseline target/parity/golden --min-ssim 0.999
target/release/we-parity bless <ids>         # only after a human accepted the visual change
target/release/we-parity bench <ids>         # CPU/RSS/GPU vs upstream
```
Run long commands in the background (tool timeouts); each parity run takes minutes.

## Conventions
- Vulkan 1.3, dynamic rendering + sync2, `ash`; every render path must report **0 validation messages**
  (`WE_DEBUG_VALIDATION=1` with `screenshot`, `--validate` with `run`).
- Performance matters (this runs all day): measure with `WE_DEBUG_TIMING`, `WE_DEBUG_GPU` and `we-parity bench`
  before and after; do not enable the validation layer in `run` by default.
- Add a unit test for new parsing/scripting logic; corpus-dependent tests must skip when content is missing.
- Debug aids are environment variables (listed in architecture.md), not new CLI flags.
