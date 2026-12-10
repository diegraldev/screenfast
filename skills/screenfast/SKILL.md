---
name: screenfast
description: Control ScreenFast (ezdit) headlessly via its `screenfast` CLI — create/inspect projects, import media, add zoom/blur/captions/keys/cursor/audio edits, probe encoders and Hex, and export MP4/WebM/GIF/SRT. Use whenever the user asks to create, edit, polish, batch-process, caption, or export a ScreenFast demo/recording, to run `screenfast …` commands, or to drive the editor from an agent script instead of the GUI.
---

# ScreenFast CLI (agent control)

Drive the ScreenFast desktop editor with no GUI/GPU interaction. Everything below is verified against `screenfast --help` and `crates/ezdit-app/src/cli/` — do not invent flags. If a flag is not listed here or in `--help`, it does not exist.

## Binary

```bash
screenfast --help
screenfast --version --json   # {"name":"screenfast","version":"0.4.0"}
```

Prefer `screenfast` on `PATH`. Fallbacks: the built binary (`target/release/screenfast`, `target/debug/screenfast`) or `cargo run -p ezdit-app -- <args>` from the repo. Any `--help`/`-h` token anywhere prints the **top-level** help (there are no per-subcommand help screens); `--version`/`-V` prints the version.

## Globals, exit codes, JSON

Global flags are accepted **anywhere** in the argument list:

| Flag | Meaning |
| --- | --- |
| `--json` | Machine-readable JSON on stdout; errors become JSON on stderr |
| `--project <p>` / `--project=<p>` | `.ezdit` bundle dir, its `project.json`, library project id, or exact library project name. Omit to use the last-opened / newest library project |
| `--app-data <dir>` / `--app-data=<dir>` | App-data dir holding the library (default: platform app data; env `SCREENFAST_APP_DATA_DIR` / `EZDIT_APP_DATA_DIR` also honoured). Use a temp dir to isolate tests/dogfood runs |

- Exit codes: `0` ok, `1` runtime error (missing project/media, encode/Hex failure, ambiguous project), `2` usage error (unknown command/flag, missing/invalid value).
- Success with `--json`: the command payload object directly on stdout (pretty JSON, no wrapper). Example: `project info` → `{id, name, path, canvas, tracks, …}`; `export run` → `{path, container, codec, width, height, frames, bytes, milliseconds, subtitlePath, …}`.
- Error with `--json`: `{"ok": false, "error": "<message>", "code": "usage" | "error"}` on stderr.
- `--help --json` → `{"help": "<HELP_TEXT>"}` (the full help text under one key).
- All value flags accept `--flag value` and `--flag=value`. Boolean-only flags (never take a value): `--json`, `--yes`, `--no-place`, `--captions-srt`, `--help`. Booleans written as values: `true|false|yes|no|1|0|on|off`.
- `--` stops flag parsing (rest are positionals).
- Edits are saved atomically to the `.ezdit` bundle on every mutating command — the same document the GUI opens. Always capture ids from `--json` output instead of guessing them.
- When no `--project` is given and the library is empty, commands fail with exit `1` telling you to pass `--project` or create a project — handle that, don't retry blindly.

## Complete command reference

Verbatim from `screenfast --help` (v0.4.0), plus source-verified notes marked †.

### project

```text
project list
project create <name> [--path <dir>] [--width 1920] [--height 1080] [--fps 60]
project info [--project <p>]
project rename <new-name> [--project <p>]
project delete <project> --yes
project dump [--project <p>]
```

`create` → JSON includes `path` (bundle root) — capture it and pass as `--project`. `--path` may be a dir (bundle folder is added under it) or a `*.ezdit` path. `delete` refuses without `--yes` (exit 2) and deletes the bundle.

### media

```text
media import <file> [--project <p>] [--track <id>] [--at <sec>] [--no-place]
media list [--project <p>]
media remove <asset-id> [--project <p>]
media probe <file>
```

`import` probes with FFmpeg, registers/copies the file into the bundle, and places a clip (default `--at` = end of timeline; `--no-place` registers only). JSON: `{id, name, clip, trackId, metadata, …}` — use `clip.id` for later `clip` edits. `media remove` also removes referencing clips and any background pointing at the asset.

### track

```text
track list [--project <p>]
track add <video|audio|webcam|sfx> [--name <n>] [--project <p>]
track remove <track-id> [--project <p>]
track set <track-id> [--mute true|false] [--lock true|false] [--name <n>] [--project <p>]
```

`webcam`/`sfx` are named shortcuts (video/audio kinds). `set` needs at least one of `--mute/--lock/--name`.

### clip

```text
clip list [--project <p>]
clip move <clip-id> --start <sec> [--track <id>] [--project <p>]
clip trim <clip-id> [--in <sec>] [--out <sec>] [--duration <sec>] [--project <p>]
clip split <clip-id> --at <sec> [--project <p>]
clip delete <clip-id> [--project <p>]
clip set <clip-id> [--speed <f>] [--volume <f>] [--mute true|false] [--fade-in <sec>] [--fade-out <sec>]
           [--opacity <f>] [--rotate <deg>] [--x <px>] [--y <px>] [--width <px>] [--height <px>]
           [--radius <px>] [--shadow <f>] [--frame none|browser|window|macos|phone|laptop]
           [--webcam-shape rect|rounded|circle|square|full] [--webcam-matte true|false] [--project <p>]
clip fill <clip-id> [--project <p>]
clip center <clip-id> [--project <p>]
```

† `clip set` also accepts `--scale <f>` (verified in `timeline.rs`, not shown in `--help`). `--shadow` is `0..1`.

### canvas

```text
canvas get [--project <p>]
canvas set [--aspect 16:9|9:16|1:1|4:3] [--width <px>] [--height <px>] [--fps <f>] [--project <p>]
canvas background [--kind solid|gradient|animated|image|video] [--color <#hex>] [--from <#hex>] [--to <#hex>]
                  [--preset <name>] [--asset <id-or-path>] [--padding <px>] [--blur <f>] [--project <p>]
canvas presets
```

`canvas presets` (JSON: `{gradient, animated, image, video, solid}`) is the source of truth for `--preset` names. Animated shader presets: `aurora, mesh, waves, plasma, sunset, silk`. `canvas background --preset <slug>` also accepts bundled image/video preset ids, names, or file stems, and gradient-palette slugs — bundled presets win on a name collision (`aurora`/`sunset` resolve to the bundled images, so use e.g. `plasma`/`mesh` for the animated shader). `--kind animated` without a preset defaults to `aurora`. `--asset` accepts a project asset id/name, a built-in preset id, or a file path (imported into the bundle; image vs video auto-detected).

### zoom

```text
zoom list [--project <p>]
zoom add --start <sec> --end <sec> [--scale <f>] [--x <0..1>] [--y <0..1>] [--project <p>]
zoom update <zoom-id> [--start <sec>] [--end <sec>] [--scale <f>] [--x <0..1>] [--y <0..1>] [--project <p>]
zoom remove <zoom-id> [--project <p>]
zoom auto [--project <p>]
zoom settings [--enabled true|false] [--default-scale <f>] [--spotlight true|false] [--motion-blur <f>] [--project <p>]
```

`zoom add` JSON → `{zoom: {id, …}}` (capture `zoom.id`). `zoom auto` regenerates zooms from recorded pointer telemetry — it requires a screen clip **with a telemetry sidecar** and exits `1` otherwise (raw ffmpeg/screen-capture files have none; fall back to manual `zoom add`). `zoom settings` with no flags just reads current settings.

### blur

```text
blur list [--project <p>]
blur add --start <sec> --end <sec> --x <0..1> --y <0..1> --width <0..1> --height <0..1>
         [--intensity <f>] [--style gaussian|pixelate|solid] [--project <p>]
blur update <blur-id> [--start <sec>] [--end <sec>] [--x <0..1>] [--y <0..1>] [--width <0..1>] [--height <0..1>]
          [--intensity <f>] [--style <s>] [--project <p>]
blur remove <blur-id> [--project <p>]
```

Coordinates/sizes are fractions of the source frame (`0..1`); `--intensity` default `0.85`. Typical redaction: `blur add --x 0.7 --y 0.1 --width 0.25 --height 0.2 --style pixelate`.

### cursor

```text
cursor get [--project <p>]
cursor set [--enabled true|false] [--style precise|soft|outline] [--size <f>] [--smoothing <f>]
           [--click-highlight true|false] [--hide-idle true|false|<sec>] [--motion-blur <f>] [--project <p>]
```

### audio

```text
audio get [--project <p>]
audio set [--master-volume <f>] [--click-volume <f>] [--click-mute true|false]
          [--typing-volume <f>] [--typing-mute true|false] [--project <p>]
audio sfx-generate [--project <p>]
```

`audio sfx-generate` builds click/typing SFX clips from telemetry (same telemetry requirement as `zoom auto`; exits `1` without a sidecar). `audio set` also retunes existing SFX clips.

### captions

```text
captions list [--project <p>]
captions add --start <sec> --end <sec> --text <str> [--project <p>]
captions update <cue-id> [--start <sec>] [--end <sec>] [--text <str>] [--project <p>]
captions remove <cue-id> [--project <p>]
captions generate [--language <lang>] [--project <p>]
captions style [--font sans|serif|mono] [--size <px>] [--position tl|tc|tr|ml|c|mr|bl|bc|br]
               [--highlight-word true|false] [--project <p>]
captions export-srt <output.srt> [--project <p>]
captions export-vtt <output.vtt> [--project <p>]
```

9-point anchors: `tl tc tr / ml c mr / bl bc br` (`bc` = bottom-centre, the usual caption home). `captions style --position …` applies that anchor to **every** caption globally and clears drag overrides; font/size/highlight also apply to all captions. `captions generate` transcribes via the Hex app — check `record hex-status --json` first; if Hex is unavailable it exits `1`, so fall back to manual `captions add` cues. `captions add` auto-spreads words across the cue for word highlighting.

### keys

```text
keys list [--project <p>]
keys add --start <sec> --end <sec> --label <str> [--project <p>]
keys remove <key-id> [--project <p>]
keys generate [--project <p>]
keys style [--enabled true|false] [--position tl|tc|tr|ml|c|mr|bl|bc|br] [--size <f>] [--opacity <f>] [--project <p>]
```

`keys generate` needs screen telemetry like `zoom auto` (exit `1` otherwise → use manual `keys add`). A label containing `+` becomes a shortcut chip.

### export

```text
export probe [--json]
export run [--project <p>] --output <file> [--format auto|mp4|webm|gif]
           [--preset 1080p|720p|4k|vertical|square|gif] [--width <px>] [--height <px>] [--fps <f>]
           [--quality low|medium|high|lossless] [--hw auto|hardware|software] [--captions-srt] [--json]
export --project <p> --output <file> ...            (shorthand for `export run`)
```

Presets: `1080p`=1920×1080@60, `720p`=1280×720@30, `4k`=3840×2160@30, `vertical`=1080×1920@60, `square`=1080×1080@60, `gif`=1280×720@15 + GIF format. Explicit `--width/--height/--fps` override the preset. †Verified aliases in `export.rs`: `--quality lossless|very-high|very_high`, `--hw hardware|hw`, `--hw software|sw`. `--captions-srt` forces an `.srt` sidecar next to the output (one is also written automatically when the project has captions). `export run` uses a lean 32 MiB / 16-entry decode cache (sequential export path, matching `export_bench`) so CLI exports stay fast and low-memory. JSON result: `{path, container, codec, audioCodec, width, height, fps, frames, durationSeconds, bytes, milliseconds, warnings, subtitlePath}` — check `warnings` and verify the file afterwards.

### record

```text
record devices [--json]
record hex-status [--json]
```

`devices` → `{cameras, microphones, systemAudio}` (`{id, label}` each). `hex-status` always exits `0`; branch on `available` (false ⇒ `{available: false, error}`; true ⇒ binary/version/model/vocabulary details).

## Recipe 1 — Create a demo from a raw screen recording

```bash
export SF="screenfast --app-data /tmp/sf-demo/appdata"   # temp app-data isolates the run

PROJ=$($SF --json project create "Launch demo" --path /tmp/sf-demo/project | jq -r .path)
$SF --project "$PROJ" --json media import ~/recordings/take.mp4 --at 0   # → .clip.id = CLIP

# Telemetry-powered steps (recorded with ScreenFast): try auto, fall back to manual.
$SF --project "$PROJ" zoom auto --json          || $SF --project "$PROJ" zoom add --start 1 --end 3 --scale 1.6 --json
$SF --project "$PROJ" keys generate --json      || $SF --project "$PROJ" keys add --start 1 --end 2 --label "Cmd+K" --json
$SF --project "$PROJ" audio sfx-generate --json || true   # needs telemetry; skip SFX otherwise

# Captions: Hex first (probe), manual cues as fallback.
$SF record hex-status --json | jq .available
$SF --project "$PROJ" captions generate --json  || $SF --project "$PROJ" captions add --start 0.5 --end 3 --text "Hello world" --json
$SF --project "$PROJ" captions style --position bc --font sans --highlight-word true --json

# Look + polish, then export MP4 + SRT + README GIF.
$SF --project "$PROJ" canvas background --kind animated --preset plasma --padding 48 --json
$SF --project "$PROJ" clip set "$CLIP" --fade-in 0.3 --fade-out 0.3 --radius 16 --json
$SF --project "$PROJ" export run --output out.mp4 --preset 1080p --quality high --captions-srt --json
$SF --project "$PROJ" export run --output out.gif --preset gif --json
```

For a recording made **with** ScreenFast (telemetry sidecar in the bundle), `zoom auto`, `keys generate` and `audio sfx-generate` succeed and manual fallbacks are unnecessary.

## Recipe 2 — Batch-polish an existing project

```bash
SF="screenfast"
PROJ=$($SF --json project list | jq -r '.projects[0].path')   # or pass name/id/path directly
CLIP=$($SF --project "$PROJ" --json clip list | jq -r '.clips[0].id')

$SF --project "$PROJ" captions style --position bc --font sans --size 52 --highlight-word true --json
$SF --project "$PROJ" blur add --start 2 --end 6 --x 0.7 --y 0.05 --width 0.25 --height 0.18 --intensity 1 --style pixelate --json
$SF --project "$PROJ" clip set "$CLIP" --fade-in 0.3 --fade-out 0.3 --radius 16 --volume 0.9 --json
$SF --project "$PROJ" export run --output polished.mp4 --preset 1080p --quality high --captions-srt --json
```

`captions style --position bc` is the global 9-point caption anchor (applies to all cues at once). Re-run `blur list` / `captions list` with `--json` to audit before/after, and `project info --json` for counts.

## Recipe 3 — Inspect before acting

```bash
screenfast --project <p> project info --json      # canvas, tracks/clips, counts, assets
screenfast --project <p> clip list --json          # ids, timing, transforms, effects
screenfast export probe --json                     # available encoders, chosen plan, fallbacks
screenfast record hex-status --json                # Hex available? model? (branch on .available)
screenfast record devices --json                   # cameras/mics/system audio before recording flows
screenfast media probe <file>                      # duration/codecs/size of a candidate file
screenfast canvas presets --json                   # valid background preset names/slugs
```

## Rules for agents

1. Always pass `--json` and parse stdout; on failure parse the stderr envelope (`code`/`error`) and fix the cause — never guess ids, preset names, or flags.
2. Capture ids from creation/import JSON (`project create` → `.path`; `media import` → `.clip.id`; `zoom/blur/captions/keys add` → nested object's `id`).
3. Probe first (`export probe`, `record hex-status`, `media probe`) and branch on the JSON (`available` fields) before generate/export steps.
4. Telemetry-required commands (`zoom auto`, `keys generate`, `audio sfx-generate`) exit `1` on plain media files — treat as "fall back to manual adds", not as fatal.
5. Verify exports after running: check the returned `path`/`bytes`/`frames` and inspect the file (e.g. `ffprobe`) before reporting success.
6. Use `--app-data <tempdir>` for throwaway/test projects so the user's real library is untouched; clean up temp dirs when done.
7. `project delete` requires `--yes`; double-check the resolved path first with `project info --json`.
