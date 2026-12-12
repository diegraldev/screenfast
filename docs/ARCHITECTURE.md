# Architecture

## System map

```
 screen / webcam / mic ──► ezdit-capture ──► fragmented MP4 + telemetry on disk
        │                                          │
        └──────────────► ezdit-media ◄─────────────┘
                        (FFmpeg decode, frame cache)
                              │
 project (ezdit-model) ──► ezdit-scene ──► ezdit-render (wgpu) ──► Rune NativeSurface (preview)
        │                                   │
        │                                   └──► ezdit-export (NV12 → encoder → MP4/WebM)
        └──► ezdit-editor (pure editing) ──► ezdit-app (Rune shell, timeline, inspector)
                                              │
 audio: ezdit-audio ◄── ezdit-media decode ───┴──► cpal preview / offline mixdown
```

The project document is the single source of truth. Media bytes live on disk in the project bundle
and are referenced by asset id. Preview and export consume the same `ezdit_scene::Scene`, so what you
see is what you get.

## Runtime model

```
UI thread (Rune, reactive + analytic springs)
  │ reads Transport (atomics), owns Store (Arc<Project> + history)
  │ sends commands, receives committed snapshots
  │ NativeSurface: compositor renders preview with zero-copy GPU texture
Decode workers (one serialised decoder per asset) ──► FrameCache ──► textures on change
Audio thread (cpal callback: no alloc, no locks) ◄── rtrb commands; drives the Transport clock
Export worker: own offscreen Compositor → NV12 → encoder → muxer
Capture workers: per source → encoder → fragmented MP4; input hooks → telemetry
ML workers: whisper / matte (lazy; never on the preview path)
```

- The playhead and preview update at display rate without rebuilding the widget tree. `view` runs
  only when visible state changes.
- Idle means ~0% CPU: Rune redraws only while playing, animating a spring or handling input.
- The UI thread never blocks on I/O, decode, encode or ML.

## Workspace

```
Cargo.toml                 workspace, pinned dependencies, lints
rust-toolchain.toml  rustfmt.toml  clippy.toml  deny.toml  .cargo/config.toml
crates/                   15 crates (see the table below)
assets/                   fonts, sounds, icons, cursors, test media
fixtures/golden/          parity fixtures for pure logic
packaging/                cargo-packager config, Flatpak manifest, platform metadata
xtask/                    repository automation
landing/                  static download page
docs/                     this file and the rest
```

| Crate             | Owns                                                                               | Purity              |
| ----------------- | ---------------------------------------------------------------------------------- | ------------------- |
| `ezdit-core`      | ids, timeline time helpers, geometry, `Transport`, `UserError`, telemetry contract | pure                |
| `ezdit-model`     | project schema, migrations, pure ops, `Store`, history, timeline↔source            | pure                |
| `ezdit-scene`     | scene builder, camera, masks, placement, render math, captions/keystrokes layout   | pure                |
| `ezdit-autoedit`  | zoom/camera planning, cursor path, speed map, keystrokes, SFX, reframe             | pure                |
| `ezdit-telemetry` | telemetry fusion, screen mapping, cursor vision                                    | pure                |
| `ezdit-editor`    | timeline math, selection, snapping, gestures, timecode, shortcuts, placement       | pure                |
| `ezdit-storage`   | bundle folders, library index, autosave, media registry                            | I/O                 |
| `ezdit-media`     | FFmpeg probe/decode/seek, frame cache, filmstrips, waveforms, audio decode         | worker threads      |
| `ezdit-render`    | wgpu compositor and WGSL passes over `ezdit-scene`                                 | GPU                 |
| `ezdit-audio`     | envelope/schedule planning, cpal playback, offline mixdown                         | pure + audio thread |
| `ezdit-export`    | offscreen render, NV12 conversion, encoders, MP4/WebM mux                          | worker threads      |
| `ezdit-capture`   | platform capture backends and the recording session                                | threads             |
| `ezdit-input`     | global mouse/keyboard hooks and permission probes                                  | threads             |
| `ezdit-ml`        | whisper captions, webcam matte, VAD, model manager                                 | worker threads      |
| `ezdit-app`       | Rune shell, timeline, preview, inspector, dialogs, HUD                             | UI thread           |

Dependency direction (enforced in review): `ezdit-app → ezdit-editor → {model, scene, autoedit,
telemetry} ← engines {media, render, audio, export, capture, input, ml} → {storage, core}`. Engines
never depend on Rune. Pure crates (`core, model, scene, autoedit, telemetry, editor`, plus
`audio::plan`) do no I/O, spawn no threads and use `#![forbid(unsafe_code)]`.

## Data model

`ezdit-model::schema` is the contract. Invariants:

- `Project.tracks` is display order, top to bottom: video tracks first, then audio tracks.
- Clips inside a track are sorted by `start` and never overlap in v1 (crossfaded neighbours overlap
  by exactly `clip.crossfade` seconds).
- Every clip time is in seconds on the timeline. `sourceIn` maps to the media file.
- Video tracks only hold visual clips; audio tracks only hold audio clips.
- Unknown fields survive a round-trip.

```text
Project {
  version, id, name, createdAt, updatedAt
  canvas: { width, height, fps }
  background: { type, from, to, angle, preset?, assetId?, blur, padding }
  tracks: Track[]           // video + audio
  captions: Caption[]
  zooms?: ZoomSegment[]     // Effects lane
  blurs?: BlurBlock[]       // redaction blocks
  cameraFocus?: CameraFocusSegment[]  // camera fullscreen spotlight segments
  keystrokes?: KeystrokeChip[]
  keystrokeStyle?: KeystrokeStyle
  assets?: ProjectAsset[]
}

Track { id, kind: video | audio, name, muted, locked, clips: Clip[] }
Clip  { id, name, kind, start, duration, sourceIn, mediaId?, transform, keyframes,
        volume, fadeIn, fadeOut, videoFadeIn, videoFadeOut, muted, effects, crop?, shadow?,
        mask?, frame?, crossfade? }
Caption { id, start, end, text, words: [{ text, start, end }] }
```

Edits are pure functions in `ezdit-model::ops` (`split_clip`, `trim_clip`, `move_clip`,
`update_clip`, `remove_clip`, `add_track`, `add_crossfade`, `ripple_delete`, `duplicate_clip`, …).
Each returns the input `Arc<Project>` unchanged when nothing changes, so the store can skip a
history entry. `timeline_to_source(clip, t)` is the only timeline→source mapping in the codebase.

### Store and history

`ezdit_model::Store` is the single document store:

- `project()` / `project_arc()` for readers and engine snapshots; `selected_clip()` and
  `select_clip()` for UI selection.
- `execute(label, EditCommand)` applies one command and pushes one undo entry (history cap 100).
- `begin_transaction(label)`, `commit_transaction()`, `cancel_transaction()` collapse a gesture into
  one undo entry; nested transactions commit only at the outermost boundary, and undo during a
  transaction cancels the gesture.
- `undo`, `redo`, `can_undo`, `can_redo`, `load_project`.
- `subscribe` / `unsubscribe` notify listeners after a committed change.

`EditCommand` carries the pure operation; `ezdit-editor::commit` and `ezdit-app` build commands from
UI intent. The store never touches the DOM, GPU, files or decode.

### Migrations and autosave

`PROJECT_VERSION` is `2`. Version 2 adds `Project.assets: [ProjectAsset]` (id, name,
`relPath`/`absPath`, fingerprint, metadata). Every additive field is optional and unknown keys are
preserved through `#[serde(flatten)] extra`, so version 1 documents round-trip unchanged. JSON uses
camelCase keys; time is `f64` seconds on the timeline and `f32` only on the GPU.

`ezdit-storage::autosave` debounces commits (600 ms), keeps only the newest snapshot, serialises
writes so an old save cannot overwrite a new one, and reports `saving | saved | error` without
rejecting the caller. Writes are atomic (temp file + rename).

## Project bundles and storage

A project is a user-movable folder:

```text
~/Videos/ezdit/<Name>.ezdit/
  project.json
  media/<assetId>.<ext>
  telemetry/<assetId>.json
  cache/                 # regenerable: filmstrips, peaks, matte caches, proxies
<app data>/library.json  # recent bundles, last opened
<app data>/models/       # whisper / matte models (SHA-256 verified)
<app data>/logs/
```

- `Bundle` creates/opens the folder and resolves `cache/` and the thumbnail path.
- `FileRegistry` owns `Project.assets`: it registers imported files, resolves relative paths,
  verifies fingerprints, relinks moved media, removes assets and reports missing ones.
- `Library` (`library.json`) lists recent projects newest-first, tracks the last opened id and is
  saved atomically.
- Media is copied into `media/` by default; "link instead" stores an absolute path plus a
  fingerprint. Deleting a project does not delete shared media automatically.
- Failures are `StorageError` values whose `Display` is one actionable sentence (quota, blocked
  folder, missing media, aborted write).

## Scene and render

`ezdit-scene` turns the document into a reusable `Scene` for one timeline time. It fills a stable
layer pool in place, so steady-state frames allocate nothing. The renderer never reads the project or
the wall clock.

- **Transforms**: centre-anchored position/scale/rotation, optional normalized crop, opacity and
  corner radius. Clip keyframes animate `scale` (log-space) and `x`/`y` (linear), with the left
  keyframe's easing.
- **Camera**: `project.zooms` drives the camera; otherwise the top-most active keyframed clip does.
  The spring ramp, normalized focus clamping and spotlight envelope are identical in preview, export
  and thumbnails. Velocity is a deterministic finite difference from one frame earlier.
- **Spotlight**: a zoom segment can dim and blur everything outside a circular focus region, tied to
  the zoom envelope so it fades in and out with the zoom.
- **Zoom effects**: `ZoomEffect` (`classic`/`tilt-3d`/`dynamic-3d`/`dolly`/`float`/`lens`) is a
  project default (`Project::zoom_effect`) with an optional per-segment override
  (`ZoomSegment.effect`, `None` inherits). `ZoomEffect::tilt` turns the eased envelope + focus
  offset into one `ZoomTilt` dynamics record — pitch/yaw/roll + perspective, window shift/lift,
  shadow shift, background counter-parallax (offset, plane scale, depth-of-field blur boost) and,
  for `lens` only, optical barrel distortion + focus vignette. Each effect owns a different
  channel combination (orbiting stage, counter-panning parallax depth, crane push, handheld sway,
  optical pop) instead of six strengths of one tilt. The record rides `CameraState` → `Camera` →
  `SceneLayer`/`SceneBackground`/`SceneLens` into the existing uniforms: the clip shader applies
  the same roll+yaw+pitch homography `ezdit_scene::project_tilt_point_with_roll` uses for cursor
  placement, the background shader pans/scales its plane in UV space, and the post pass warps
  around the lens centre — one draw call per layer, no allocations, exactly flat at 1×, and the
  post/background work is skipped entirely while a channel is zero. The inspector pickers offer
  only `classic`/`tilt-3d`/`float`/`lens`; `dynamic-3d` and `dolly` remain deserializable schema
  variants (older projects still render them) but are no longer selectable. The Lens warp never
  touches the webcam: while it is active the compositor draws webcam layers (`SceneLayer.is_webcam`)
  after the post pass, on top of its output.
- **Masks**: `rounded`, `circle`, `square`, `rectangle` and `full`, with feather. The static
  shape always renders: legacy `mask.borderWidth`/`borderColor` and shape-transition
  `mask.keyframes` stay deserializable for old projects but are never evaluated (webcam layers
  never draw a border).
- **Camera fullscreen**: a `project.camera_focus` segment eases the webcam layer from its
  authored PiP rect into the active screen layer's exact rendered rect — margins, corner
  radius and mask included, but not its drop shadow: the webcam's own shadow opacity fades
  by `(1 - p)` to `0.0` as it expands — and back (`camera_focus_weight_at`, smoothstep
  ramps clamped proportionally to the segment; `apply_camera_focus` takes a
  `CameraFocusTarget` resolved from the screen layer before it fades, falling back to the
  padded canvas rect with an 18px radius when no screen/video layer is active), morphing
  its mask toward the screen's rounded mask, while screen layers scale to 0.96 about the
  canvas centre and fade out. Outside a segment (or with no webcam on screen) the envelope
  is `0` and the scene is untouched. Segments are added only from the timeline Effects
  (`+`) dropdown (default 4.0s long, 0.85s ramps); the webcam card no longer offers it.
- **Webcam matte**: `Clip.effects.matte` marks a camera clip for background removal. The layer
  shader multiplies the person alpha into the colour alpha with a softness ramp. A missing mask
  renders the unmasked frame; the render loop never waits.
- **Device frames**: `macos`, `browser`, `laptop` and `phone` chrome drawn with SDFs; bezel thickness
  scales with the layer. The phone frame is only a titanium rim around a thin black bezel —
  nothing (no pill, camera dot or home bar) is ever drawn over its screen content.
- **Padding**: `background.padding` (0–100) insets content by `1 − padding/100 × 0.4`.
- **Fades and crossfades**: `videoFadeIn`/`videoFadeOut` produce a full-frame fade from/to black;
  `clip.crossfade` blends the incoming clip over the outgoing one across the actual overlap.
- **Caption/keystroke layout** is pure and unit-tested: safe margins, wrapping, karaoke word timing,
  chip merging and hold limits.

### Render API

```rust
let mut compositor = Compositor::new(device.clone(), queue.clone());
compositor.resize(width, height)?;                       // preview backing size
compositor.render(&scene, &frames, &options, &target)?;  // preview texture or offscreen target
```

- `RenderTarget` names the destination view, its size and its format (`Rgba8Unorm`, `Bgra8Unorm`
  and sRGB variants). `render_frame` creates a throwaway compositor for thumbnails and export.
- `FrameSource::frame` returns CPU RGBA, NV12/I420 planes, or a texture the media engine already
  uploaded. CPU planes convert with the stream's colour matrix in `yuv.rs` at upload time. The cache
  is keyed by asset id and a per-frame identity (`frame_key`, else the buffer identity); unchanged
  frames never re-upload, and a missing frame keeps the last good texture.
- `SceneLayer::asset_id` is `clip.media_id` for real media and `clip.id` for demo clips, so one
  `FrameSource` serves both.
- `RenderOptions::overlays` carries project-owned overlay content (captions, caption theme,
  keystroke chips and style, redaction blocks, canvas size). `RenderOptions::fps` drives the
  motion-blur shutter.
- `next_render_scale` steps preview resolution through `1 / 0.85 / 0.7 / 0.55` from measured
  compositor frame time; export always renders at project resolution.

### GPU pipeline

1. **Background**: one fullscreen pass. Solid, linear or radial gradient, image/video with
   object-fit cover, or one of six animated presets (`aurora`, `mesh`, `waves`, `plasma`, `sunset`,
   `silk`). Image/video blur runs a dual-Kawase chain at half resolution (0.8 ms at 1080p).
2. **Layers**: one draw call per visible clip, bottom track first. The vertex shader expands the quad
   for shadow and device frame; the fragment shader computes the shape SDF, mask morph, feather,
   shadow, crop/cover UVs and optional chrome. Matte clips sample the person alpha texture. Output
   is premultiplied alpha.
3. **Fade to black**: one fullscreen fill when active.
4. **Post**: camera motion blur (8-tap directional, gated below 0.5 px/frame, capped at 16 px) and,
   when a spotlight is active, an 8-tap outside-focus blur/dim that keeps the focus sharp. A still
   camera with no spotlight skips both loops.
5. **Cursor**: one SDF pass draws the themed glyph and click ring after the post pass, so camera
   blur and spotlight cannot smear it.
6. **Captions**: rasterised with `ab_glyph` into a project-resolution texture only when the active
   caption, style or word changes; composited through the viewport rect.
7. **Keystrokes**: burned-in chips after captions.
8. **Redaction blocks**: each active block captures its rotated AABB into a 512 px scratch target,
   runs one horizontal and one vertical 9-tap Gaussian, then composites through a rounded feathered
   mask. Up to 8 per frame, two scratch textures, no per-frame allocations.
9. **Present**: the overlay target is converted once into the requested target format.

Textures live in a per-asset cache. A texture is uploaded only when the source frame identity
changes; targets re-allocate only on resize. Frame budget at 1080p: < 4 ms GPU, < 2 ms CPU, zero
allocations in the steady-state loop.

### Cursor overlay contract

The cursor is a pure sample, consumed by both preview and export:

- `ezdit-autoedit` builds one `CursorPath` per screen clip from its telemetry, and
  `CursorOverlay::sample(t, out)` returns the visual state: hotspot in normalized source coordinates,
  clip id, style (`precise`, `soft`, `outline`), shape, size, opacity, idle visibility, velocity blur
  and click ripple.
- `ezdit-scene` maps that point through the clip's crop and placed rect, so the cursor follows
  trims, camera moves and padding.
- The app's preview flow and `ezdit-export` pass the same sampler into `RenderOptions`, so style,
  size, idle hide, smoothing, clicks and blur agree frame for frame.
- `effects.cursor == false` wins: the sampler returns `None` and no overlay is drawn. A disabled
  clip never shows a cursor.

Build the overlay once per clip/telemetry pair, not per frame; `sample` reuses its output and
allocates nothing.

## Media pipeline

`ezdit-media` is the only crate that talks to FFmpeg.

- `MediaEngine` owns the asset registry, one serialised decoder worker per asset and a byte-budgeted
  frame cache. Decoding always happens off the caller's thread.
- `import(path)` probes and registers a file; `register(id, path, metadata)` restores a project
  asset. `probe(path)` is also available through `MediaProvider`.
- `get_frame` / `get_frame_lease` decode the exact frame at a source time; `scrub_frame` returns the
  preceding keyframe first and warms the exact frame in the background; `prefetch` decodes a short
  look-ahead run.
- `FrameLease.pixels` is an `Arc<FramePixels>`: cloning is cheap and the bytes stay valid after cache
  eviction until the last lease drops. `FrameLease.color` carries the stream's `ColorMatrix`,
  `ColorTransfer` and `ColorRange`; never assume BT.709.
- `filmstrip` writes PNG thumbnails under the bundle `cache/` directory, `waveform` returns
  interleaved min/max peaks and `decode_audio` returns interleaved f32 PCM for a range.
- Decode work runs on the asset's worker thread, but the getters wait for the answer on the calling
  thread. Call them from a decode/render worker, never the UI thread; cache hits stay synchronous.
- Software decode is the default. `decode::try_hardware_decoder` is the single hwaccel seam.
- The `demo` feature (enabled by default) renders procedural screen and webcam frames keyed by clip
  id, so preview, render and UI work without FFmpeg.

Filmstrips and peaks are regenerable and cached by fingerprint + generation parameters, so reopening
a project does not decode thumbnails again.

## Audio

`ezdit-audio` splits into a pure planner, a realtime mixer and an offline mixdown.

- `plan` resolves placements, fades, equal-power crossfades, track volume, mute and solo into
  `PlannedAudioClip`s with piecewise-linear gain envelopes. Preview and export both use it.
- `Mixer` owns fixed-size segment and buffer arrays. It drains `MixerCommand`s from an `rtrb` ring,
  mixes into an interleaved f32 block and pushes retired buffers back through a second ring, so the
  audio callback never allocates, locks or drops memory. A counting-allocator test guards this.
- `AudioClock` is the playback master: one atomic frame counter advanced by the callback.
  `sync_transport` (control thread only) corrects `Transport` drift; the callback never touches the
  transport or its listeners.
- `PlaybackEngine` decodes 10 s chunks 2.5 s ahead on a worker thread through the `AudioSource` seam,
  applies live gain/fade edits by re-planning active segments and follows an attached transport.
- `render_mixdown` streams the same planner to interleaved 48 kHz stereo f32 for export, warning
  instead of aborting on a decode failure.

## Export

`ezdit-export` owns the offline pipeline: plan → capability probe → audio mixdown → offscreen
render → NV12 → FFmpeg → container. It never reads transport state.

```rust
let plan = plan_export(&project, &settings)?;
let caps = probe_capabilities(&capability_options(&plan, &settings));
let result = export_project(&project, &options, &callbacks)?; // writes and atomically renames
```

- `plan_export` resolves output size (multiples of four), fps, frame count (`ceil(duration * fps)`),
  bitrate, audio settings, the 9:16/1:1 crop path and the filename.
- `probe_capabilities` parses `ffmpeg -encoders` and probes candidates with a few black frames: MP4
  H.264/HEVC/AV1 and WebM VP9/AV1, hardware encoders first, then LGPL/BSD software encoders
  (`libopenh264`, `libsvtav1`, `libaom-av1`, `libvpx-vp9`). Results are cached per settings key.
- `ExportMedia` is the media seam; `ExportFrameSource` primes exactly the frames in the resolved
  `Scene`. `CancelToken` makes the mixdown and frame loop cooperative.
- `ExportTarget::File` writes through a `.part` sibling and renames into place;
  `Auto`/`Memory`/`Bundle` resolve to scratch files that `ExportResult::cleanup` may delete.
- The GPU half renders into an `Rgba8Unorm` offscreen target, runs packed BT.709 NV12 compute
  passes into one storage buffer, and overlaps mapping with rendering and encoding through three
  staging slots. Audio streams from `render_mixdown_chunks` into a raw f32 scratch file and is muxed
  by the same FFmpeg process.
- Progress reports phase, frame, percent, ETA, encoded bytes and audio frames; `ExportTimings`
  records render, decode, encode, audio and finalize time.

## Recording and capture

`ezdit-capture` splits capture from orchestration. Platform backends implement `CaptureBackend`
(video through `FrameSink`, system audio through `AudioSink`) and `EncoderFactory` supplies one
`VideoEncoder` per source.

`RecordingSession` owns the phase machine (`idle → countdown → recording ↔ paused → stopping →
stopped`, plus `cancelled`), the pause-excluding `RecorderClock`, telemetry and finalisation. The
shell calls `start(options)`, `tick()` from its 250 ms ticker, `pause`/`resume`/`toggle_pause`,
`stop` or `cancel`, and `subscribe` for snapshots.

Encoders and file writes run on a worker thread; the platform sink only stamps the active take time
and sends frames over a channel, so the UI thread never encodes or touches disk. Video is written as
fragmented MP4 (one `moof`/`mdat` per second or keyframe) from AVCC samples plus the encoder's `avcC`
configuration, atomically renamed from `<name>.part`. Microphone audio is captured through cpal and
written as float WAV until the platform audio encoder lands. `RecordingResult` lists the assets
(`media/<session>-<kind>.mp4|wav`), the telemetry track (with `hudRects`) and the JSON telemetry file
for the importer.

The recorder accepts an optional telemetry bridge. Input hooks stamp events on the same `Clock` as
capture, so click and keystroke times line up with the video. After a take lands, the media library
places the clips and — with the Auto-zoom preference on — runs the auto-zoom plan on the screen clip
in the same undo entry.

### Platform backends

- **macOS** (`platform/macos`): ScreenCaptureKit for the screen and desktop audio, nokhwa for the
  webcam. Surface ids are `display:<CGDirectDisplayID>` / `window:<CGWindowID>`. Display filters
  exclude this process's windows so the recorder HUD never enters the pixels. Frames arrive as BGRA
  and convert to packed RGBA on ScreenCaptureKit's queue; audio arrives as PCM and is decoded to
  interleaved `f32`. System audio needs macOS 13; `MACOSX_DEPLOYMENT_TARGET` is at least 12.3.
- **Windows** (`platform/windows`): Windows Graphics Capture for monitors and windows, WASAPI
  shared-mode loopback for system audio, nokhwa for the webcam. Surface ids are `display:<index>`
  and `window:<hex-handle>`; `exclude_window_from_capture(hwnd)` marks the HUD with
  `WDA_EXCLUDEFROMCAPTURE`.
- **Linux** (`platform/linux`): `xdg-desktop-portal` ScreenCast; the system dialog is the
  monitor/window picker, a dedicated thread owns the PipeWire main loop, converts CPU-mapped or
  linear DMA-BUF frames to RGBA and forwards them. System audio is the default sink's `.monitor`
  source through cpal; the webcam uses nokhwa over V4L2.

The portal negotiates `CursorMetadataMode::Metadata`, keeping the pointer out of the pixels and
describing it through `SPA_META_Cursor`. `cursor_telemetry()` yields normalized samples;
`needs_vision_fallback()` is true when the compositor advertised metadata but never sent it (niri
today). While no SPA sample has arrived, the capture thread also runs cursor vision on the
converted frames (strict confidence floor, latest-frame mailbox). At stop, the recorder worker
re-anchors the relative evdev track onto the absolute measurements (`reanchor_track`): SPA
samples directly, vision samples only when their movement agrees with the evdev deltas — on
compositors that hide the cursor from the pixels without sending metadata there is nothing for
vision to see, and static artwork false positives must not become anchors. A high-confidence
vision fix that disagrees with dead reckoning by more than 2% of the screen after a >0.5 s
pointer-event gap (or with vision motion of its own) is a compositor warp resync: fusion snaps
to it exactly and emits an absolute move there, instead of leaving the warp as a permanent
offset. On niri (embedded cursor mode, the only accurate source there) the capture thread also
erases the burned-in native arrow at the detected tip so the editor's styled cursor is not
doubled, while the vision samples still feed fusion. Input events are stamped from the take
origin itself (`TelemetryProviderContext::origin` → `InputBackend::start_at`), never rebased
onto the first event. The finished track is
written both next to the media (`<session>-telemetry.json`, which loaders still accept) and as
the canonical `<bundle>/telemetry/<assetId>.json` sidecar preview and export read.

### Permissions and the HUD

- macOS: Screen Recording is required for capture; Camera and Microphone for those sources; global
  input needs Accessibility (and Input Monitoring for keyboard events). System audio comes from
  ScreenCaptureKit on macOS 13+.
- Windows: no capture permission prompts. Protected content (DRM, some secure desktop surfaces)
  captures as black and is reported; system audio uses WASAPI loopback with no setup.
- Linux: the portal dialog is the permission. Global input needs read access to
  `/dev/input/event*` (usually the `input` group). System audio uses the default sink monitor.
- The floating HUD is a transparent, borderless, always-on-top Rune window. Windows and macOS
  exclude it from capture (`WDA_EXCLUDEFROMCAPTURE` / `NSWindowSharingNone`); Linux compositors have
  no portable exclusion, so the HUD collapses to a small dot whose screen rect is recorded for
  masking in the edit. Details and per-OS troubleshooting live in [RECORDER.md](RECORDER.md).

## Global input

`ezdit-input` captures global mouse and keyboard events for auto-zoom and keystrokes.

- `InputSession::start_at(origin, sink)` installs the hooks and stamps every event's `t` in seconds
  from `origin`, which the recorder passes as the capture clock's instant. `stop()` drops the sink,
  so no events reach the app outside a take.
- `rdev` covers Windows, macOS and X11; `evdev` covers Wayland. On Wayland the cursor position comes
  from PipeWire cursor metadata (or cursor vision); keyboard events still need `/dev/input` access.
- `probe_permissions()` reports macOS Accessibility/Input Monitoring and Linux `/dev/input` access;
  `PermissionKind::fix()` returns the one-sentence remedy shown in onboarding.

## ML

`ezdit-ml` exposes plain synchronous functions plus worker-friendly processors. ML runs on worker
threads, initialises lazily and never sits on the preview or export critical path. Media never leaves
the machine.

- **Model manager** — `ModelManager` maps `<app data>/models` to the `MODELS` registry. `status`
  reports `ready | partial | missing`; `download` resumes `.part` files, reports byte progress and
  verifies the pinned SHA-256 before promoting a file. GPU backends are compile-time features
  (`gpu-metal`, `gpu-vulkan`, `gpu-cuda`); loading falls back to the CPU.
- **Captions** — `Transcriber::load` / `from_manager` own a whisper.cpp context. `transcribe` takes
  16 kHz mono `f32`, an optional ISO language (or `None` for auto-detect), a cancel flag and a
  progress callback, and returns a `Transcript` with word timestamps. `caption_layout`,
  `caption_edit` and `vad` are pure helpers that turn words into ordinary schema captions and
  detect speech/idle regions. `audio` handles resampling and chunking.
- **Webcam matte** — MODNet (512px portrait matting) runs through `ort`. Frames are
  downscaled preserving aspect ratio (dynamic `[batch, 3, H, W]` in `-1..1`, multiples of 32),
  the single-channel alpha output (in `[0, 1]`) feeds `MaskSmoother`'s temporal lerp, optional
  soft threshold and feathered edge. `matte_cache` prepares a
  time-indexed, byte-budgeted cache for export; a missing mask renders the unmasked frame. The shipped
  model is the registry entry `modnet-webcam-portrait` (`MATTE_MODEL_ID`, one-click download
  from the webcam card, `EZDIT_MATTE_MODEL` override for development); `OnnxMatteProcessor` adopts
  the model's native fixed input size for fixed-shape overrides and preserves aspect ratio for
  dynamic-input models. The app's `MatteController` owns reconciliation: it prepares
  caches on a worker for blur-enabled clips (plus best-effort prewarm), publishes immutable
  `ProjectMattes` snapshots to preview/export, and surfaces missing-model/failure states through the
  inspector instead of failing silently.
- **Speech activity** — a deterministic energy + zero-crossing VAD with an adaptive noise floor,
  hangover and padding. It needs no model, so auto-edit can compress idle stretches.

## Auto-edit and pure editors

`ezdit-autoedit` and `ezdit-editor` are pure, deterministic and framework-free, so preview, export
and headless tests share the same values.

- `plan_auto_zoom`, `build_zoom_segments`, `zoom_segments_for_clip` and `apply_auto_zoom_to_project`
  turn click clusters into editable `ZoomSegment`s, remapped onto one clip's visible window.
  Generated blocks carry resolved `rampIn`/`rampOut`; user blocks are never modified.
- `camera_at` samples the camera (scale, focus, velocity, spotlight, resolved zoom effect and its
  eased tilt) from the current user-edited segments; the plan carries the project default effect
  (`ZoomPlan.default_effect`). It is a pure function of `t`, so seeking is exact.
- `build_cursor_path` / `sample_cursor` / `CursorOverlay` produce the offline, spring-smoothed
  cursor; `cursor_motion_blur` and `cursor_appearance` own ripple/squash timing.
- `plan_speed_segments` / `create_speed_map` are the only output↔source time mapping.
  `build_keystroke_chips` and `plan_sfx` turn telemetry into chips and audio clips.
- `plan_reframe` / `sample_reframe` produce the smooth 9:16 or 1:1 export crop.
- `ezdit-editor` owns timeline math, snapping, selection, pending gestures, preview manipulation,
  timecode, shortcuts, placement and save status. UI widgets call these functions and apply the
  resulting document to the store.

## Seams

Cross-crate contracts are traits so engines and UI can be developed and tested independently:

| Seam                    | Defined in      | Implemented by                             |
| ----------------------- | --------------- | ------------------------------------------ |
| `Store` + `EditCommand` | `ezdit-model`   | model ops                                  |
| `Transport`             | `ezdit-core`    | UI, audio clock                            |
| `FrameSource`           | `ezdit-render`  | render texture cache fed by `ezdit-media`  |
| `MediaProvider`         | `ezdit-media`   | FFmpeg engine; `demo` feature for fixtures |
| `AudioSource`           | `ezdit-audio`   | `ezdit-media` decode                       |
| `MatteSource`           | `ezdit-scene`   | `ezdit-ml` matte cache                     |
| `CaptureBackend`        | `ezdit-capture` | per-OS backends                            |
| `InputBackend`          | `ezdit-input`   | rdev / evdev backends                      |
| `Encoder`               | `ezdit-export`  | hardware and software encoders             |
| `ExportMedia`           | `ezdit-export`  | `ezdit-media` adapter                      |

The `ezdit-media` `demo` feature (enabled by default) renders procedural screen and webcam frames,
so preview, render and UI work without FFmpeg or a real recording.

## Packaging, releases and the landing page

- `cargo xtask package` builds the platform installer through `cargo-packager`: `.app`/`.dmg` on
  macOS, `.msi`/NSIS on Windows, AppImage/`.deb`/`.rpm` on Linux. `packaging/` holds the app
  metadata and the Flatpak manifest; `cargo xtask bundle-ffmpeg` stages the LGPL FFmpeg dynamic
  libraries next to the binary.
- `.github/workflows/release.yml` builds installers for macOS, Windows and Linux on a version tag,
  uploads them to a GitHub Release with checksums, and deploys `landing/` so the download page
  always points at the latest assets.
- Builds are unsigned by default ($0). Code signing and notarisation are optional additions and
  never block a release. The download page states the extra OS steps (macOS **Open Anyway**,
  Windows SmartScreen **More info → Run anyway**).
- The landing page is a static, dependency-free build. It has one job: explain the product, show
  one real editor frame and link to the installers. It does not run the editor in a browser.
- The app has no backend, no telemetry and no media upload. Model downloads and update checks are
  the only network requests, and both are explicit.

## Performance

- Preview: 1080p60 with every effect, CPU < 2 ms and GPU < 4 ms per frame.
- The render loop and audio callback allocate nothing. Counting-allocator tests in
  `ezdit-render/tests/allocation.rs`, `ezdit-scene/tests/allocation.rs` and
  `ezdit-audio/tests/realtime_no_alloc.rs` guard this.
- `ezdit-render/tests/frame_budget.rs` renders 1080p with every effect and uses GPU timestamp
  queries where available; release builds assert the budget (software adapters skip the GPU
  assertion).
- The compositor is instrumented with the `profiling` crate: `ezdit.frame`, `ezdit.textures`,
  `ezdit.background`, `ezdit.layers`, `ezdit.post`, `ezdit.cursor`, `ezdit.overlays` and
  `ezdit.present` nest per frame; `ezdit.scene_build` covers the scene builder. Build with
  `--features puffin` to record them for `puffin_viewer`.
- One draw call per visible layer, one texture upload per changed frame, on-demand decode with a
  byte-budgeted cache, lazy ML and heavy codecs, cold start < 500 ms.

## Conventions

- Pure crates use `#![forbid(unsafe_code)]`; `unsafe` is limited to FFI modules with `// SAFETY:`.
- No `unwrap`/`expect`/`panic!` outside tests. Every `UserError`/`StorageError` `Display` is one
  actionable sentence.
- Edits are pure functions returning the input unchanged when nothing moves; one gesture is one
  undo entry.
- `timeline_to_source(clip, t)` is the only timeline→source mapping; the speed map is the only
  output↔source mapping.
- Golden fixtures in `fixtures/golden/` are the parity oracle for ported logic.
- UI is a pure `view` of state; handlers mutate and Rune recommits. New interaction uses native
  springs and layout rather than web workarounds.

## Historical notes

This section records decisions that used to live in separate documents.

- **Desktop companion removed.** The browser needed a separate tray app to see the pointer outside
  the tab. The native app installs global hooks in-process (`ezdit-input`), so there is no loopback
  server, pairing token, origin check or companion installer.
- **Cursor overlay** was documented separately as an integration contract between the renderer, the
  sampler and the inspector; its rules now live in "Cursor overlay contract" above.
- **Landing page** used to be the editor host at `/editor/`; that routing, the service worker kill
  switch and the COOP/COEP rules are gone with the browser build. The page now serves downloads.
- The complete TS PWA architecture is preserved in git history.
