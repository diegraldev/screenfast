# Credits — built-in Canvas backgrounds

Every built-in background is an **original procedural artwork** rendered
for ezdit (analytic mesh gradients, aurora ribbons, liquid-silk waves and
studio sweeps; numpy/PIL, then a light Gaussian finish). No third-party
photography or footage is shipped, so there are no licences to attribute
and nothing to clear: the files below are ezdit's own work, released with
the project. This replaces the previous CC0/Public Domain nature
photography catalog with curated studio wallpapers in the spirit of
Screen Studio / OpenScreen / Recordly / Cap demo backdrops — calm,
centre-weighted, and safe behind screen recordings.

Delivery formats: `images/` are 1920×1080 WebP; `videos/` are 1280×720
H.264 yuv420p at 30 fps whose motion terms all advance by exactly 2π
over the 4 s loop, so each loop is seamless by construction (the scene
builder wraps `time % duration`). Thumbnails are 480×270 WebP previews
derived from the shipped images and from the first frame of each loop.

## Images (`images/`, 1920×1080 WebP)

| Shipped file | Subject | Notes |
| --- | --- | --- |
| `sonoma-mesh.webp` | macOS Sonoma-style mesh gradient (magenta / ember / cyan / violet) | Blurred colour-field blobs over a deep indigo base |
| `sequoia-aurora.webp` | Sequoia aurora over a dark hill silhouette | Layered emerald / teal / violet aurora ribbons |
| `liquid-silk.webp` | Liquid silk waves (violet / blue / magenta) | Warped horizontal colour ramp with flowing sheen bands |
| `obsidian-aurora.webp` | Near-black obsidian studio aurora | Faint teal / violet ribbons on an almost-black base |
| `sunset-abstract.webp` | Warm sunset abstract | Plum-to-amber gradient, glowing sun, silk banding |
| `frosted-studio.webp` | Light frosted-glass studio | Pastel mesh on a pale backdrop (light demos) |
| `midnight-studio.webp` | Midnight-blue studio sweep | Central spotlight with a seamless-backdrop floor curve |
| `slate-studio.webp` | Neutral slate studio | Graphite mesh with steel, indigo and ember accents |

## Videos (`videos/`, H.264 yuv420p, 30 fps, 4.0 s seamless loops)

| Shipped file | Subject | Loop construction |
| --- | --- | --- |
| `aurora-flow.mp4` | Aurora ribbons drifting over the hill silhouette | Ribbon phases advance one full turn per loop |
| `mesh-drift.mp4` | Sonoma mesh blobs orbiting slowly | Each blob centre traces a closed ellipse per loop |
| `silk-waves.mp4` | Liquid-silk waves flowing sideways | Warp phase advances exactly 2π per loop |
| `sunset-glow.mp4` | Sunset glow with a breathing sun | Sun position/pulse use sin(phase)/sin(2·phase) |

## Picker thumbnails (`thumbs/`)

480×270 WebP previews derived from the shipped material above; they exist
only so the Canvas picker can show a real preview instead of a swatch.

## Sizes

Images total ≈ 0.11 MB (8–22 kB each), videos ≈ 0.98 MB
(188–355 kB each), thumbnails ≈ 0.02 MB — ≈ 1.1 MB embedded in total.
