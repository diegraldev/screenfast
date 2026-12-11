# Roadmap

The browser → native migration is complete: the TypeScript PWA is deleted, the Rust workspace is the
product, and the app ships as installers from GitHub Releases.

This page tracks what comes next.

## Where we are

| Area        | State                                                                 |
| ----------- | --------------------------------------------------------------------- |
| Editor      | Rune shell, timeline, preview, inspector, dialogs, command palette     |
| Engines     | wgpu compositor, FFmpeg media, cpal audio, offline export              |
| Recording   | macOS ScreenCaptureKit, Windows Graphics Capture, Linux portal/PipeWire |
| Auto-edit   | Zoom, cursor, keystrokes, SFX, speed map, reframe                      |
| ML          | Whisper captions, ONNX webcam matte, VAD, verified model downloads     |
| Packaging   | `cargo xtask package`, unsigned GitHub Releases for macOS/Windows/Linux |
| Docs        | Rust-only; architecture, stack, recorder, product and UI are current    |

## 1.0 — hardening

- **Release quality**: install/launch/record/edit/export on clean VMs for macOS 13+, Windows 10/11
  and a Wayland and X11 desktop; fix platform-specific capture and audio edge cases.
- **Crash safety**: recover an interrupted recording and autosave on relaunch; verify the fragmented
  MP4 writer against a hard kill.
- **Export coverage**: validate H.264 and HEVC paths on Intel, AMD and Apple GPUs; add explicit
  messages for missing hardware encoders instead of silent software fallback.
- **Performance**: hold 1080p60 with every effect on the reference laptops; keep the allocation
  tests and frame-budget tests honest on CI hardware.
- **Accessibility**: full keyboard path for every editing action, screen-reader labels for timeline
  clips and inspector controls, reduced-motion setting.
- **Docs and onboarding**: first-run permission walkthrough per OS, sample project, short demo
  recording, troubleshooting page for capture/audio.

## 1.1 — distribution and trust

- Code signing and notarisation for macOS and Authenticode for Windows (optional, pipeline-ready).
- App auto-update with signed manifests and a rollback-safe installer.
- Flatpak Flathub submission and AppImage/deb/rpm repository metadata.
- Crash/error reporting that is opt-in, local-first and never includes media or project contents.
- Checksums and a reproducible-build note beside every release asset.

## 1.2 — editor depth

- Keyframe UI for transform, mask and background animation on the timeline.
- Richer captions: per-word styling, speaker labels, translation as an optional local model.
- More background presets and an import path for user background videos with the same zero-copy
  texture path as media.
- Timeline quality-of-life: multi-select, ripple trim across tracks, markers, nested sequences if the
  document model stays simple.
- Better proxy workflow for 4K screen recordings on laptops.

## Later

- Beat/emphasis detection from keystrokes and speech for automatic pacing.
- Project templates and reusable style presets.
- Linux cursor metadata everywhere (compositor support), reducing reliance on cursor vision.
- Plugin boundary for effects only if a real need appears; keep the core small.

## Explicit non-goals

- Cloud rendering, accounts, collaboration or hosted media.
- A browser build: the product depends on native capture, hardware encode and a GPU-native UI.
- Full NLE scope (3D, multicam, grading scopes, bezier mask editing).
- GPL/AGPL dependencies or models in the shipped binary.
