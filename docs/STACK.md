# Stack

Chosen for the native rewrite (2026) and pinned in `Cargo.toml` / `Cargo.lock`. Every pick optimizes
for one of: 1080p60 editing, hardware media, $0 licensing, or a small team shipping in parallel.

## Core

| Area        | Choice                                          | Why                                                                                                 |
| ----------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| Language    | Rust 2024, pinned in `rust-toolchain.toml`      | One language for engine + UI; memory safety without a GC; native performance.                        |
| UI          | **Rune** (`anomalyco/rune`, MIT), pinned git rev | GPU-native UI with Taffy layout, Parley text, AccessKit a11y, analytic 120 Hz springs and a headless testing mode built for agents. |
| GPU         | `wgpu` (Vulkan / Metal / DX12) + WGSL           | Same compositor on every OS; zero-copy video surfaces; shaders are testable and portable.            |
| Build       | Cargo workspace, `sccache` in CI                 | Reproducible incremental builds; per-crate boundaries enforce the architecture.                      |
| Quality     | `rustfmt`, `clippy -D warnings`, nextest, `cargo-deny`, `insta` | Replaces Biome, Vitest, Playwright and the bundle-size check.                        |

## Media

| Area            | Choice                                                                 | Why                                                                                     |
| --------------- | ---------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Decode / encode | FFmpeg 9 via `ffmpeg-next`, dynamically linked (LGPL)                  | Broadest codec support, hardware decode/encode on every OS, no GPL code in the binary.   |
| Hwaccel         | VAAPI/Vulkan, VideoToolbox, D3D11VA; NVENC/QSV/AMF/VAAPI/VideoToolbox/MediaFoundation encoders | OS encoders are faster and avoid shipping software x264/x265.       |
| Software fallback | OpenH264 (BSD), SVT-AV1/rav1e                                     | Permissive licences; used only when no hardware path exists.                             |
| Container / mux | FFmpeg muxer, fragmented MP4 while recording                            | Crash-tolerant takes and a normal MP4 on disk without an extra dependency.               |
| Audio I/O       | `cpal` (output, mic, WASAPI loopback), `rubato`, `rtrb`                 | Cross-platform device access, resampling, and a lock-free ring for the realtime callback. |
| Screen capture  | ScreenCaptureKit · Windows Graphics Capture · xdg-desktop-portal + PipeWire | Native, OS-supported capture with proper permission prompts and cursor metadata.     |
| System audio    | ScreenCaptureKit audio · WASAPI loopback · PipeWire monitor             | Replaces the browser capability matrix entirely.                                         |
| Webcam          | `nokhwa` (AVFoundation / Media Foundation / V4L2)                       | One API for all three platforms.                                                         |
| Global input    | `rdev` (Win/mac/X11), `evdev` (Wayland)                                 | The old companion app moves into the process; no loopback server, token or pairing.      |
| Hotkeys         | `global-hotkey` (Win/mac/X11), GlobalShortcuts portal (Wayland)         | Start/stop recording while another app is focused.                                       |

## AI

| Area         | Choice                                                        | Why                                                                              |
| ------------ | ------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| Captions     | `whisper-rs` (whisper.cpp; Vulkan/Metal/CUDA features)         | Word timestamps, fully offline, GPU or CPU, no Python or browser runtime.         |
| Webcam matte | `ort` (ONNX Runtime; DirectML/CoreML/CUDA EPs) with the MediaPipe selfie segmenter converted to ONNX | Fast on-device segmentation under a permissive model licence. |
| VAD          | In-house energy + zero-crossing detector                       | Deterministic, model-free, cheap enough for the preview path.                     |

Models are downloaded on first use into `<app data>/models`, SHA-256 verified and cached offline.
No GPL models (for example RVM) are shipped or downloaded.

## State, data and UI

| Area        | Choice                                             | Why                                                                                         |
| ----------- | -------------------------------------------------- | ------------------------------------------------------------------------------------------- |
| Store       | `ezdit-model::Store` (`Arc<Project>` + history)     | Pure edits, structural sharing, one undo entry per user action, cheap snapshots for engines. |
| Transport   | `ezdit-core::Transport` (atomics)                   | The playhead updates at display rate without rebuilding the widget tree.                     |
| Project     | Bundle folders + `serde_json`                       | User-movable projects, diffable JSON, streaming media next to the document.                  |
| App data    | `directories` + atomic writes (temp + rename)       | Correct paths per OS and no half-written project files.                                     |
| Styling     | Rune elements over `theme.rs` tokens                 | One palette, native layout; no CSS runtime or stylesheet cascade.                            |
| Dialogs     | `rfd`                                               | Native open/save dialogs and file pickers.                                                   |
| Errors/logs | `thiserror`, `tracing` + rolling log file           | User-readable messages and a log the user can attach to a bug report.                        |

## Packaging and distribution

| Area        | Choice                                                              | Why                                                                  |
| ----------- | ------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Installers  | `cargo-packager` (`.dmg`/`.app`, `.msi`/NSIS, AppImage/`.deb`/`.rpm`) + Flatpak manifest | $0, reproducible, runs on GitHub-hosted runners.        |
| Releases    | Unsigned GitHub Releases with checksums                              | Signing is optional and never blocks a release.                      |
| Landing     | Static download page (`landing/`)                                   | Links to the release assets; no editor build in the browser any more. |
| CI          | GitHub Actions: fmt, clippy, test, deny on Linux/macOS/Windows      | Same checks agents run locally.                                      |
| Signing     | Optional (`codesign`/`notarytool`, Authenticode)                    | Can be added later without changing the pipeline.                    |

## Deliberately rejected

- **Tauri/Electron + web UI**: frames would cross a webview or IPC boundary at 1080p60; WebKitGTK
  and WebView2 cannot match a native `wgpu` surface.
- **Iced / egui / GPUI / Slint**: all viable Rust UIs, but Rune has the highest visual ceiling plus a
  headless mode that lets agents verify layout and interaction without screenshots.
- **libx264/libx265 (GPL)**: cannot be shipped in a permissively licensed binary. Hardware encoders
  plus OpenH264/SVT-AV1 cover the same use cases.
- **A browser build**: recording permissions, system audio and hardware encoding are inconsistent or
  missing outside Chromium; the desktop app removes the whole capability matrix.
- **Cloud rendering or accounts**: local-first is the product, not a setting.
