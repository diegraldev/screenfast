<p align="center">
  <img src="assets/screenfast.svg" width="200" alt="ScreenFast" />
</p>

<h1 align="center">ScreenFast</h1>

<p align="center">
  <strong>Fast, local-first video editing for software demos.</strong><br />
  A native desktop app built in Rust and rendered with Rune. Record, auto-zoom, caption, matte and
  export a hardware-encoded MP4. Nothing leaves your machine.
</p>

## What it does

- **Record** the desktop, a window or a display, plus webcam, microphone and system audio. A
  floating native HUD keeps the timer and controls above your other apps and stays out of the
  recording where the OS allows it.
- **Auto-zoom** from real pointer telemetry: clicks and cursor movement become editable zoom blocks
  on the Effects lane, with spring camera motion and optional motion blur.
- **Keys**: recorded keystrokes become editable chips on the Keys lane and click/typing SFX clips on
  generated audio tracks.
- **Look**: animated backgrounds, padding, shadows, device frames, webcam shapes and a virtual
  green screen from an on-device matte.
- **Captions**: word-level Whisper transcripts, editable in the timeline and burned into preview and
  export. Models are downloaded once and verified locally.
- **Edit**: multi-track timeline, split, trim, snapping, fades, crossfade, voiceover, blur and
  redaction blocks — all with unlimited undo/redo.
- **Export**: deterministic offline render to H.264/HEVC MP4 (VP9/AV1 WebM where available), 16:9,
  9:16 or 1:1, with the platform hardware encoder and the same scene the preview shows.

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
| `cargo xtask generate-sfx`           | Regenerate the bundled click/typing sounds            |
| `cargo xtask package`                | Build the installer for the current platform          |
| `cargo xtask bundle-ffmpeg`          | Stage the LGPL FFmpeg dynamic libraries               |
| `cargo run -p ezdit -- --snap …`     | Headless screenshot/tree/script for UI checks         |

See [AGENTS.md](AGENTS.md) for the full conventions and the definition of done.

## Documentation

- [Product requirements](docs/PRODUCT.md)
- [Stack and rationale](docs/STACK.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Recorder and permissions](docs/RECORDER.md)
- [UI direction](docs/UI_PLAN.md)
- [Roadmap](docs/ROADMAP.md)
- [Contributing](docs/CONTRIBUTING.md)
- [Migration history](docs/history/RUST_MIGRATION.md)

## Stack at a glance

Rust 2024 · Rune UI · `wgpu` + WGSL · FFmpeg 9 (LGPL) · ScreenCaptureKit / Windows Graphics Capture
/ PipeWire · WASAPI loopback · `cpal` + `rtrb` · `whisper-rs` · ONNX Runtime · `serde_json` project
bundles · `cargo-packager` · nextest + insta + `cargo-deny`.

## Platform support

| Platform           | Record                        | Edit | Export                       |
| ------------------ | ----------------------------- | ---- | ---------------------------- |
| macOS 13+          | Full (ScreenCaptureKit)       | Full | H.264/HEVC via VideoToolbox  |
| Windows 10/11      | Full (WGC + WASAPI loopback)  | Full | H.264/HEVC via Media Found.  |
| Linux (Wayland/X11)| Full (portal + PipeWire)      | Full | H.264/HEVC/VP9/AV1 via VAAPI |

Missing permissions and unsupported codecs surface as one actionable message; the app never writes
a corrupt file. Details per OS are in [docs/RECORDER.md](docs/RECORDER.md).

## Licence

MIT. FFmpeg is dynamically linked under LGPL; no GPL or AGPL code ships in the binary.
