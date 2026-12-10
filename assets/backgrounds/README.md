# Built-in Canvas backgrounds

Demo-friendly presets shipped with the app and offered in the Canvas
Background picker under the Image and Video tabs, above the project's own
media-library picks.

| Folder   | Files                                                                          | Format                          |
| -------- | ------------------------------------------------------------------------------ | ------------------------------- |
| `images/`| `aurora`, `sunset`, `cobalt`, `ember`, `emerald` (`.webp`)                     | 1920×1080 mesh wallpapers, ~11 kB each |
| `videos/`| `aurora-drift`, `sunset-breathe`, `cobalt-flow`, `ember-glow`, `violet-mesh` (`.mp4`) | 1280×720 H.264 yuv420p, 4.0 s seamless loops, 186–259 kB each |

## Provenance

All ten presets were **generated in-tree** for ezdit (smooth mesh-gradient
blobs composited with NumPy and encoded with FFmpeg/libx264 and libwebp);
they contain no third-party footage, stills or samples, and are released
under the project's MIT licence with no attribution requirement.

The videos are seamless by construction: every blob centre, radius and alpha
is a sine of `2πt/4s`, so frame *t* = 4.0 s is identical to frame *t* = 0.
Verified with `ffprobe` (4.00 s, h264/yuv420p, 30 fps) and by comparing the
last frame against the first (mean abs. difference ≈ 2/255, versus ≈ 11–19
for ordinary 0.5 s motion).

## Runtime

The app embeds all ten files (`crates/ezdit-app/src/engines.rs`). On startup
they are materialised under `<app_data>/backgrounds/{images,videos}/` and
registered with the media engine under deterministic ids (`bg-img-aurora`,
`bg-vid-cobalt-flow`, …), exactly like the bundled SFX sounds — so picking a
preset works from any working directory, and a project saved with one
exports on any machine (export re-materialises on demand). Video presets
store `duration = 4.0` on the project background; the scene builder wraps
`time % duration`, so loops repeat cleanly in preview and export.
