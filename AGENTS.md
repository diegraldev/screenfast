# AGENTS.md

**ezdit** is a local-first desktop video editor for software demos (Rust workspace under `crates/`,
UI built with [Rune](https://github.com/anomalyco/rune)). Do not port browser workarounds from
[docs/history/RUST_MIGRATION.md](docs/history/RUST_MIGRATION.md).

## Commands

```bash
cargo run -p ezdit                    # desktop app
cargo xtask verify                    # full DoD: fmt, clippy, nextest, cargo deny
cargo xtask verify --quick            # fast pre-push gate (<15s, pure crates)
cargo xtask install-hooks             # wire .githooks/pre-push
cargo xtask generate-sfx              # regenerate assets/sounds/{click,typing}.wav
cargo xtask package                   # build platform installer
cargo xtask bundle-ffmpeg             # stage LGPL FFmpeg libraries
cargo run -p ezdit --features puffin  # frame profiler scopes for puffin_viewer
```

Headless UI checks (no display; debug builds):

```bash
cargo run -p ezdit -- --tree /tmp/tree.json --settle
cargo run -p ezdit -- --script /tmp/events.json --frames 60 --every 6 --strip /tmp/strip.png
cargo run -p ezdit -- --snap /tmp/ezdit.png --at 0.4 --size 1280x800
```

Prefer `--tree` + `--script` over screenshots (max 1–2 PNGs per UI task as a final sanity check).

## Folder map

| Path                     | Owns                                                                        |
| ------------------------ | --------------------------------------------------------------------------- |
| `crates/ezdit-core`      | ids, time (`f64` s), geometry, `Transport`, `UserError`, telemetry contract |
| `crates/ezdit-model`     | project schema, migrations, pure ops, `Store`, history, timeline↔source     |
| `crates/ezdit-scene`     | pure scene builder, camera, masks, captions/keystrokes layout               |
| `crates/ezdit-autoedit`  | pure auto-zoom, camera, cursor path, speed map, SFX, reframe                |
| `crates/ezdit-telemetry` | pure fusion, screen mapping, cursor vision                                  |
| `crates/ezdit-editor`    | pure timeline math, selection, snapping, gestures, timecode, shortcuts      |
| `crates/ezdit-storage`   | project bundles, library index, autosave, media registry                    |
| `crates/ezdit-media`     | FFmpeg probe/decode/seek, frame cache, filmstrips, waveforms, audio decode  |
| `crates/ezdit-render`    | wgpu compositor and WGSL passes over `ezdit-scene`                          |
| `crates/ezdit-audio`     | audio planning, cpal playback, offline mixdown                              |
| `crates/ezdit-export`    | offscreen render → NV12 → encoder → MP4/WebM mux                            |
| `crates/ezdit-capture`   | per-OS screen/webcam/audio capture and the recording session                |
| `crates/ezdit-input`     | global mouse/keyboard hooks and permission probes                           |
| `crates/ezdit-ml`        | Whisper captions, webcam matte, VAD, model manager                          |
| `crates/ezdit-app`       | binary `ezdit`: Rune shell, timeline, preview, inspector, dialogs, HUD      |
| `packaging/`             | cargo-packager config, Flatpak manifest, platform metadata                  |
| `xtask/`                 | repository automation (`verify`, `install-hooks`, `generate-sfx`, `package`, `bundle-ffmpeg`) |
| `assets/`                | fonts (Geist, Geist Mono), sounds, icons, cursors                           |
| `fixtures/golden/`       | parity fixtures for pure logic                                              |

Dependency direction: `ezdit-app → ezdit-editor → {model, scene, autoedit, telemetry} ← engines
{media, render, audio, export, capture, input, ml} → {storage, core}`. Engines never depend on Rune.
Long-form docs live only under `docs/`.

## Invariants

- `unsafe` is allowed only in FFI modules (`media`, `capture`, `input`, render interop) with a `// SAFETY:` comment.
- Errors use `thiserror` enums with one actionable sentence in `Display`, logged with `tracing`, and surfaced to the UI; never fail silently.
- Time is `f64` seconds on the timeline (`f32` on GPU). `timeline_to_source(clip, t)` is the only timeline→source mapping; the speed map is the only output↔source mapping.
- Edits are pure functions in `ezdit-model::ops` returning the input unchanged (`Arc::ptr_eq`) on no-ops. One user edit = one undo entry (cap 100); gestures use `begin_transaction` / `commit_transaction` / `cancel_transaction`.
- Project JSON uses `#[serde(rename_all = "camelCase")]`, preserves unknown fields with `#[serde(flatten)] extra: serde_json::Map<String, Value>`, and must round-trip.
- UI `view` is pure; mutate only in handlers. Read `crates/ezdit-app/RUNE_API.md` and do not crawl the Rune source tree.
- Update `fixtures/golden/` with any behaviour change in a pure crate; document cross-crate public APIs in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Performance budgets

- Preview: 1080p60 with all effects, CPU < 2 ms and GPU < 4 ms per frame. Zero allocations in the render loop or audio callback (guarded by counting-allocator tests).
- Never block the UI thread on I/O, decoding, encoding, or ML; use channels and worker threads.
- One draw call per visible layer; upload a texture only when its source frame changes.
- Decode on demand with a byte-budgeted frame cache; initialise ML and heavy codecs lazily; cold start < 500 ms.

## Workflow

- Solo trunk-based on `main`. Run `cargo xtask verify` before pushing (`.githooks/pre-push` enforces `verify --quick`). Subagents never run `git push`.
