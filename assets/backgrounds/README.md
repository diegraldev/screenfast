# Built-in Canvas backgrounds

Studio-grade demo backdrops shipped with the app and offered in the
Canvas Background picker under the Image and Video tabs, above the
project's own media-library picks.

| Folder    | Files                                                                           | Format                                                        |
| --------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| `images/` | `sonoma-mesh`, `sequoia-aurora`, `liquid-silk`, `obsidian-aurora`, `sunset-abstract`, `frosted-studio`, `midnight-studio`, `slate-studio` (`.webp`) | 1920×1080 original procedural studio wallpapers, 8–22 kB each |
| `videos/` | `aurora-flow`, `mesh-drift`, `silk-waves`, `sunset-glow` (`.mp4`)               | 1280×720 H.264 yuv420p, 30 fps, 4.0 s seamless loops, 188–355 kB each |
| `thumbs/` | one 480×270 WebP per preset                                                     | Picker previews (real frames, not swatches)                   |

## Provenance

All twelve presets are **original procedural artwork** rendered for ezdit
(macOS-style mesh gradients, aurora ribbons, liquid-silk waves, frosted
and midnight studio sweeps) — no third-party photography or footage, so
no licence attribution is required. See [`CREDITS.md`](CREDITS.md).

The videos are seamless by construction: every motion term is a function
of a phase that advances by exactly 2π over the loop (orbiting mesh
blobs, drifting aurora phases, silk warp, breathing sunset glow), so the
last frame is adjacent to the first and the wrap point has no jump.
Verified with `ffprobe` (h264/yuv420p, 30 fps, 120 frames, 4.000 s).

## Runtime

The app embeds all twelve files plus their thumbnails
(`crates/ezdit-app/src/engines.rs`). On startup they are materialised
under `<app_data>/backgrounds/{images,videos}/` and registered with the
media engine under deterministic ids (`bg-img-sonoma-mesh`,
`bg-vid-aurora-flow`, …), exactly like the bundled SFX sounds — so
picking a preset works from any working directory, and a project saved
with one exports on any machine (export re-materialises on demand).
Video presets store their full loop length as `duration` on the project
background; the scene builder wraps `time % duration`, so loops repeat
cleanly in preview and export. The picker tiles draw the embedded
thumbnails via a lazily decoded `NativeSurface` cache; selecting a
preset only rewrites `project.background`, so applying one never blocks
the UI thread on decoding.

Projects saved with the previous nature-photography ids
(`bg-img-calm-ocean`, `bg-vid-ocean-sunset`, …) no longer resolve to a
bundled preset; re-pick one of the studio presets from the picker.
