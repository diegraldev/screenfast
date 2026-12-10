<p align="center">
  <img src="assets/screenfast.svg" width="200" alt="ScreenFast" />
</p>

<h1 align="center">ScreenFast</h1>

<p align="center">
  <strong>Fast, local-first video editing for software demos.</strong><br />
  A native desktop app in Rust, with a <a href="https://github.com/anomalyco/rune">Rune</a> UI and a
  <a href="https://github.com/gfx-rs/wgpu">wgpu</a> compositor. Record, auto-zoom, caption, matte and
  export a hardware-encoded MP4, WebM or GIF. Nothing leaves your machine.
</p>

<p align="center"><strong>v0.4.0</strong></p>

## Performance at a glance

| | ScreenFast v0.4.0 | Typical Electron recorder |
| --- | --- | --- |
| Stripped binary | **~54 MB** | — |
| Idle memory (RSS) | **~183 MB** | installer alone is 200–272 MB |
| GPU frame submit at 1080p60 | **~1.5 ms** | — |
| CPU per frame at 1080p60 | < 2 ms | — |
| Cold start to an interactive window | < 500 ms | — |

No browser runtime, no bundled Chromium, no server render, no upload.

## What's new in v0.4.0

- **Synchronized multi-stream capture** — screen, webcam, microphone and system audio are recorded
  as aligned, separate sources on one timeline, with late-starting sources re-aligned to a shared
  clock.
- **Auto-zoom with a pinned webcam** — pointer telemetry still becomes editable zoom blocks, and the
  webcam now stays pinned in place while the screen zooms underneath it.
- **Layered direct-manipulation canvas** — drag and resize captions, keystrokes, blur blocks, the
  webcam and the screen directly on the preview, hit-tested in z-order. Hold **Shift** (or Lock
  ratio) to aspect-lock any resize.
- **Draggable fade curves** — fade pins on the timeline can be dragged to shape clip fades and
  crossfades by hand.
- **Real recorded sound effects** — clicks and typing are genuine recordings (a real mouse-switch
  click and a mechanical keyboard), not synthesised blips, mixed quietly by default.
- **Built-in backgrounds** — five seamless looping video backgrounds and five mesh-gradient images
  ship in the binary, alongside animated shader presets and your own media.
- **[Hex](https://anoma.ly/hex) transcription** — captions are transcribed locally on the GPU by the
  Hex app, with its vocabulary swaps, replacements and spoken-formatting pipeline applied, so
  product names come out spelled right. Whisper remains available as a fallback path.
- **More export formats** — hardware-accelerated MP4 and WebM, a palette-optimised **GIF** preset
  (≤15 fps, ≤720p long edge, for READMEs and posts), and **SRT/VTT subtitle export** — an `.srt`
  sidecar lands next to your MP4 from the export dialog, and the export engine renders WebVTT too.

## Features

- **Record** the desktop, a window or a display, plus webcam, microphone and system audio. A
  floating native HUD keeps the timer and controls above your other apps and stays out of the
  recording where the OS allows it.
- **Auto-zoom** from real pointer telemetry: clicks and cursor movement become editable zoom blocks
  on the Effects lane, with spring camera motion and optional motion blur.
- **Keys**: recorded keystrokes become editable chips on the Keys lane, with real recorded
  click/typing SFX on generated audio tracks.
- **Look**: animated backgrounds, built-in looping video and image backgrounds, padding, shadows,
  device frames, webcam shapes and a virtual green screen from an on-device matte.
- **Captions**: word-level transcripts from [Hex](https://anoma.ly/hex) (local, GPU-accelerated),
  editable in the timeline and burned into preview and export — or exported as an SRT/VTT sidecar.
  Models are downloaded once and verified locally.
- **Edit**: multi-track timeline, split, trim, snapping, draggable fade pins, crossfade, voiceover,
  blur and redaction blocks — all with undo/redo, and a canvas you manipulate directly.
- **Export**: deterministic offline render to H.264/HEVC MP4, VP9/AV1 WebM where available, or a
  palette GIF, in 16:9, 9:16 or 1:1, with the platform hardware encoder and the same scene the
  preview shows.

Everything runs locally. There is no account, no server render and no upload.

## Install

Download the installer for your platform from
[GitHub Releases](https://github.com/diegraldev/screenfast/releases/latest):

| Platform | Package                                  |
| -------- | ---------------------------------------- |
| macOS    | `.dmg` / `.zip` (Apple silicon)          |
| Windows  | `.msi` / NSIS `.exe`                     |
| Linux    | `.AppImage`, `.deb` and `.rpm`           |

Ubuntu/Debian users can install the `.deb` directly; Fedora users can run
[`packaging/linux/install-fedora.sh`](packaging/linux/install-fedora.sh). A Flatpak manifest lives in
[`packaging/flatpak/`](packaging/flatpak/) while Flathub submission is pending.

The builds are unsigned by default: macOS needs **Open Anyway** in System Settings, and Windows
SmartScreen needs **More info → Run anyway**. Code signing is optional and never blocks a release.

For captions, install [Hex](https://anoma.ly/hex) and open it once to finish setup. ScreenFast
detects it automatically and guides you if it's missing or stopped.

## Build from source

Requires Rust stable (the pinned toolchain in `rust-toolchain.toml` installs automatically), a Vulkan
or Metal capable GPU, and FFmpeg 9 development libraries.

```bash
cargo run -p ezdit       # build and launch the editor
cargo xtask package      # build a platform installer
```

Platform prerequisites:

- **macOS 13+**: Xcode command line tools, `brew install ffmpeg pkg-config`. System audio needs
  macOS 13; screen capture needs the Screen Recording permission.
- **Windows 10/11**: the MSVC toolchain and FFmpeg via `vcpkg install ffmpeg:x64-windows` (set
  `FFMPEG_DIR` to `…\vcpkg\installed\x64-windows`).
- **Linux**: the development packages listed in
  [`.github/workflows/rust.yml`](.github/workflows/rust.yml) (PipeWire, Wayland, ALSA, FFmpeg,
  Vulkan). Wayland capture goes through the xdg-desktop-portal ScreenCast dialog.

## Development

| Command                              | What it does                                          |
| ------------------------------------ | ----------------------------------------------------- |
| `cargo run -p ezdit`                 | Run the desktop app                                   |
| `cargo check --workspace -q`         | Type check without linking                            |
| `cargo fmt --all --check`            | Formatting check                                      |
| `cargo clippy --workspace --all-targets -- -D warnings` | Lints                            |
| `cargo nextest run --workspace`      | Unit and integration tests                            |
| `cargo deny check`                   | Licence and advisory checks                           |
| `cargo xtask generate-sfx`           | Validate the bundled click/typing recordings          |
| `cargo xtask package`                | Build the installer for the current platform          |
| `cargo xtask bundle-ffmpeg`          | Stage the LGPL FFmpeg dynamic libraries               |
| `cargo run -p ezdit -- --snap …`     | Headless screenshot/tree/script for UI checks         |

See [AGENTS.md](AGENTS.md) for the full conventions and the definition of done.

## CLI & Agent Control

The same binary is a headless, scriptable CLI — no GUI needed to create projects, import media,
add zoom/blur/captions/keys edits, or export. Exit codes are `0` ok / `1` error / `2` usage, and
`--json` (accepted anywhere) switches stdout to machine-readable JSON:

```bash
screenfast --help
screenfast --json project create "Launch demo"
screenfast --project "Launch demo" --json media import take.mp4 --at 0
screenfast --project "Launch demo" export run --output out.mp4 --preset 1080p --quality high --captions-srt --json
screenfast --project "Launch demo" export run --output out.gif --preset gif --json
```

Agents (OpenCode/Claude/Codex) should use the bundled skill at
[`skills/screenfast/SKILL.md`](skills/screenfast/SKILL.md) — full command reference, JSON/exit-code
contract, and end-to-end recipes (demo-from-recording, batch polish, inspect-first). Copy it to
`~/.config/opencode/skills/screenfast/SKILL.md` to make it available to OpenCode sessions.

## Documentation

- [Product requirements](docs/PRODUCT.md)
- [Stack and rationale](docs/STACK.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Recorder and permissions](docs/RECORDER.md)
- [UI direction](docs/UI_PLAN.md)
- [Roadmap](docs/ROADMAP.md)
- [Contributing](docs/CONTRIBUTING.md)
- [Migration history](docs/history/RUST_MIGRATION.md)

## Built on

- **[Rune](https://github.com/anomalyco/rune)** — the native Rust UI framework (Taffy layout, Parley
  text) ScreenFast's shell is built with.
- **[Hex](https://anoma.ly/hex)** ([source](https://github.com/anomalyco/hex)) — local,
  GPU-accelerated transcription. ScreenFast talks to the installed Hex app for captions.
- **[wgpu](https://github.com/gfx-rs/wgpu)** + WGSL — the GPU compositor behind preview and export.
- **[FFmpeg](https://ffmpeg.org)** 9 (LGPL, dynamically linked) — decode, hardware encode and mux.
- **[ONNX Runtime](https://onnxruntime.ai)** — on-device inference for the webcam matte and voice
  activity detection.

Rust 2024 · Rune UI · `wgpu` + WGSL · FFmpeg 9 (LGPL) · ScreenCaptureKit / Windows Graphics Capture
/ PipeWire · WASAPI loopback · `cpal` + `rtrb` · Hex · `whisper-rs` · ONNX Runtime · `serde_json`
project bundles · `cargo-packager` · nextest + insta + `cargo-deny`.

## Platform support

| Platform           | Record                        | Edit | Export                             |
| ------------------ | ----------------------------- | ---- | ---------------------------------- |
| macOS 13+          | Full (ScreenCaptureKit)       | Full | H.264/HEVC via VideoToolbox; GIF   |
| Windows 10/11      | Full (WGC + WASAPI loopback)  | Full | H.264/HEVC via Media Found.; GIF   |
| Linux (Wayland/X11)| Full (portal + PipeWire)      | Full | H.264/HEVC/VP9/AV1 via VAAPI; GIF  |

Missing permissions and unsupported codecs surface as one actionable message; the app never writes
a corrupt file. Details per OS are in [docs/RECORDER.md](docs/RECORDER.md).

## Licence

MIT. FFmpeg is dynamically linked under LGPL; no GPL or AGPL code ships in the binary. Bundled
sound and background assets carry their own licences — see `assets/sounds/README.md`,
`assets/backgrounds/README.md` and `packaging/THIRD_PARTY_LICENSES.md`.
