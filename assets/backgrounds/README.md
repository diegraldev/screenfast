# Built-in Canvas backgrounds

Demo-friendly presets shipped with the app and offered in the Canvas
Background picker under the Image and Video tabs, above the project's own
media-library picks.

| Folder    | Files                                                                           | Format                                                        |
| --------- | ------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| `images/` | `misty-mountains`, `calm-ocean`, `desert-dunes`, `twilight-ridge`, `alpine-lake`, `night-fjord`, `dark-forest`, `arid-delta` (`.webp`) | 1920×1080 real CC0 / Public Domain photography, 25–155 kB each |
| `videos/` | `ocean-sunset`, `calm-ocean`, `twilight-clouds` (`.mp4`)                        | 720p-class H.264 yuv420p, 30 fps seamless ping-pong loops, 423–592 kB each |
| `thumbs/` | one 480×270 WebP per preset                                                     | Picker previews (real frames, not swatches)                   |

## Provenance

All eleven presets are **real photographs / footage** released under CC0
or Public Domain on Wikimedia Commons — no generated gradients, no
third-party footage under restrictive licences. Exact source URLs,
authors and licences are recorded in [`CREDITS.md`](CREDITS.md).

The videos are seamless by construction: each loop plays a short excerpt
forward and then the same frames in reverse (ping-pong), so the last
frame is adjacent to the first frame's predecessor and the wrap point has
no jump. Verified with `ffprobe` (h264/yuv420p, 30 fps) and by comparing
the last frame against the first (mean abs. difference ≈ 2–6/255).

## Runtime

The app embeds all eleven files plus their thumbnails
(`crates/ezdit-app/src/engines.rs`). On startup they are materialised
under `<app_data>/backgrounds/{images,videos}/` and registered with the
media engine under deterministic ids (`bg-img-calm-ocean`,
`bg-vid-twilight-clouds`, …), exactly like the bundled SFX sounds — so
picking a preset works from any working directory, and a project saved
with one exports on any machine (export re-materialises on demand).
Video presets store their full loop length as `duration` on the project
background; the scene builder wraps `time % duration`, so loops repeat
cleanly in preview and export. The picker tiles draw the embedded
thumbnails via a lazily decoded `NativeSurface` cache; selecting a
preset only rewrites `project.background`, so applying one never blocks
the UI thread on decoding.
