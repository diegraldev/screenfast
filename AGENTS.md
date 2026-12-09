# AGENTS.md

## Project

**ezdit** is a fast, local-first desktop video editor for software demos. It records the screen,
webcam, mic and system audio, then edits with auto-zoom, styled cursors, backgrounds, captions and
webcam mattes, and exports MP4 with the platform hardware encoder. Distributed as a native app for
macOS, Windows and Linux; nothing is uploaded.

The TypeScript PWA is gone. The app is a Rust workspace under `crates/`; the UI is built with
[Rune](https://github.com/anomalyco/rune). The migration record lives in
[docs/history/RUST_MIGRATION.md](docs/history/RUST_MIGRATION.md); do not port browser workarounds
from it.

## Stack

Rust 2024 (toolchain pinned in `rust-toolchain.toml`) · Rune UI (pinned git rev) · `wgpu` + WGSL ·
FFmpeg 9 (LGPL, dynamically linked) · `cpal` + `rtrb` · `whisper-rs` · `ort` (ONNX) · `serde` +
project bundles on disk · `cargo-packager` · `rstest`/`insta`/nextest · `cargo-deny`. Details and
rationale in [docs/STACK.md](docs/STACK.md).

## Commands

```bash
cargo run -p ezdit                  # the desktop app
cargo check --workspace -q          # fast type check
cargo fmt --all --check             # formatting
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace       # or: cargo test --workspace -q
cargo deny check                    # licences + advisories

cargo xtask generate-sfx            # regenerate assets/sounds/{click,typing}.wav
cargo xtask package                 # build the platform installer
cargo xtask bundle-ffmpeg           # stage the LGPL FFmpeg libraries
cargo run -p ezdit --features puffin  # frame profiler scopes for puffin_viewer
```

Headless UI checks (Rune runtime, no display; debug builds):

```bash
cargo run -p ezdit -- --snap /tmp/ezdit.png --at 0.4 --size 1280x800
cargo run -p ezdit -- --tree /tmp/tree.json --settle
cargo run -p ezdit -- --script /tmp/events.json --frames 60 --every 6 --strip /tmp/strip.png
```

Prefer the text tree + scripted inputs + virtual clock over screenshots. Render at most 1–2 PNGs per
UI task as a final sanity check. Never work around a missing key by screenshot-looping.

## Folder map

| Path                   | Owns                                                                        |
| ---------------------- | --------------------------------------------------------------------------- |
| `crates/ezdit-core`    | ids, time (`f64` s), geometry, `Transport`, `UserError`, telemetry contract |
| `crates/ezdit-model`   | project schema, migrations, pure ops, `Store`, history, timeline↔source     |
| `crates/ezdit-scene`   | pure scene builder, camera, masks, captions/keystrokes layout               |
| `crates/ezdit-autoedit`| pure auto-zoom, camera, cursor path, speed map, SFX, reframe               |
| `crates/ezdit-telemetry` | pure fusion, screen mapping, cursor vision                                |
| `crates/ezdit-editor`  | pure timeline math, selection, snapping, gestures, timecode, shortcuts      |
| `crates/ezdit-storage` | project bundles, library index, autosave, media registry                    |
| `crates/ezdit-media`   | FFmpeg probe/decode/seek, frame cache, filmstrips, waveforms, audio decode  |
| `crates/ezdit-render`  | wgpu compositor and WGSL passes over `ezdit-scene`                          |
| `crates/ezdit-audio`   | audio planning, cpal playback, offline mixdown                              |
| `crates/ezdit-export`  | offscreen render → NV12 → encoder → MP4/WebM mux                            |
| `crates/ezdit-capture` | per-OS screen/webcam/audio capture and the recording session                |
| `crates/ezdit-input`   | global mouse/keyboard hooks and permission probes                           |
| `crates/ezdit-ml`      | Whisper captions, webcam matte, VAD, model manager                          |
| `crates/ezdit-app`     | binary `ezdit`: Rune shell, timeline, preview, inspector, dialogs, HUD      |
| `packaging/`           | cargo-packager config, Flatpak manifest, platform metadata                  |
| `xtask/`               | repository automation (`generate-sfx`, `package`, `bundle-ffmpeg`)          |
| `assets/`              | fonts (Geist, Geist Mono), sounds, icons, cursors                           |
| `fixtures/golden/`     | parity fixtures for pure logic                                              |

Dependency direction: `ezdit-app → ezdit-editor → {model, scene, autoedit, telemetry} ← engines
{media, render, audio, export, capture, input, ml} → {storage, core}`. Engines never depend on Rune.

Docs live in `docs/`. Do not add long-form docs elsewhere.

## Conventions

- Edition 2024. `#![forbid(unsafe_code)]` in pure crates. `unsafe` only in FFI modules of media,
  capture, input and render interop, each with a `// SAFETY:` comment.
- No `unwrap()` / `expect()` / `panic!` outside tests (`clippy::unwrap_used`, `expect_used` deny).
  Use `Result` with `thiserror` enums whose `Display` is one actionable sentence a user can read.
  Errors reach a toast or status line and are logged with `tracing`; never fail silently.
- Time is `f64` seconds on the timeline; GPU values are `f32`. `timeline_to_source(clip, t)` is the
  only timeline→source mapping; the speed map is the only output↔source mapping.
- Edits are pure functions in `ezdit-model::ops` that return the input unchanged (`Arc::ptr_eq`) when
  nothing changes. One user edit = one undo entry (history cap 100); gestures use
  `begin_transaction` / `commit_transaction` / `cancel_transaction`.
- Serde: `#[serde(rename_all = "camelCase")]`; keep unknown fields with
  `#[serde(flatten)] extra: serde_json::Map<String, Value>`; project JSON must round-trip.
- Files are named by role in snake_case: `compositor.rs`, `export_mp4.rs`, `auto_zoom.rs`. Public
  items get rustdoc. Prefer `rg -n` with paths over listing directories.
- UI: `view` is a pure function of state; mutate only in handlers. New UI work uses Rune's native
  capabilities (Taffy layout, Parley text, analytic springs) rather than cloning web compromises.
  Read `crates/ezdit-app/RUNE_API.md` and do not crawl the Rune source tree.
- Golden fixtures in `fixtures/golden/` are the parity oracle for ported logic; add or update one
  with any behaviour change in a pure crate.

## Performance rules

- Preview: 1080p60 with all effects, CPU < 2 ms and GPU < 4 ms per frame. **No allocations in the
  render loop or the audio callback** (pools and preallocated buffers; counting-allocator tests
  guard both).
- The UI thread never blocks on I/O, decoding, encoding or ML; use channels and worker threads.
- One draw call per visible layer. Upload a texture only when its source frame changes.
- Decode on demand; never hold whole videos in memory. The frame cache has a byte budget.
- ML and heavy codecs initialise lazily. Cold start to an interactive window is < 500 ms.

## Definition of done

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -q -- -D warnings
cargo nextest run --workspace        # or: cargo test --workspace -q
cargo deny check
```

New pure logic has tests; ported pure logic passes its golden fixtures. Cross-crate public APIs are
documented in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Ship flow

One task = one branch `rs-<task-id>-<slug>` = one PR. Commit → `git fetch origin && git rebase
origin/main`. For `Cargo.lock` conflicts, take `origin/main` and re-run `cargo check`. Re-verify the
DoD, push, then `gh pr create` with a short body (what / why / how verified / new deps + licences).
Final reply: ≤ 10 bullets (built, public APIs, known
gaps), with this last line:

`PR <full URL>, head <SHA>, checks and reviews <state>`
