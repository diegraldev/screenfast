//! Headless, agent-controllable CLI for ScreenFast.
//!
//! Dispatched from `main.rs` *before* any Rune/GPU/Wayland startup: with no
//! arguments (or the Rune dev flags `--snap`/`--tree`/`--script`, or a
//! `.ezdit` bundle path) the GUI launches exactly as before; with `--help`,
//! `--version`, or any subcommand the process runs one command and exits.
//!
//! Exit codes are deterministic: `0` success, `1` runtime error, `2` usage
//! error. Every command accepts `--json` (machine-readable stdout) and
//! `--project <path|id|name>` (a `.ezdit` bundle path, a library project id,
//! or a library project name). Edits go through `ezdit-model` pure ops and
//! atomic `ezdit-storage` bundle saves, so CLI and GUI documents are identical.

mod effects;
mod export;
mod media;
mod parse;
mod project;
mod record;
mod text;
mod timeline;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ezdit_model::{Clip, Project, Track};
use ezdit_storage::{Bundle, LibraryStore, ProjectBundle};
use serde_json::{Value, json};

pub(crate) use parse::CliError;

use parse::{error, usage};

/// Subcommand words that switch the binary into CLI mode.
const SUBCOMMANDS: &[&str] = &[
    "project", "media", "track", "clip", "canvas", "zoom", "blur", "cursor", "audio", "captions",
    "keys", "export", "record",
];

/// Global options extracted from anywhere in the argument list.
#[derive(Clone, Debug)]
pub(crate) struct Globals {
    /// `--json` was given.
    pub(crate) json: bool,
    /// `--project <path|id|name>`.
    pub(crate) project: Option<String>,
    /// `--app-data <dir>` (defaults to the platform app-data folder).
    pub(crate) app_data: Option<PathBuf>,
}

impl Globals {
    /// Resolves the effective app-data directory.
    #[must_use]
    pub(crate) fn app_data_dir(&self) -> PathBuf {
        if let Some(dir) = &self.app_data {
            return dir.clone();
        }
        for var in ["SCREENFAST_APP_DATA_DIR", "EZDIT_APP_DATA_DIR"] {
            if let Ok(value) = std::env::var(var)
                && !value.is_empty()
            {
                return PathBuf::from(value);
            }
        }
        crate::engines::app_data_dir()
    }
}

/// One project bundle loaded for editing.
pub(crate) struct Ctx {
    /// Bundle root on disk.
    pub(crate) root: PathBuf,
    /// Bundle handle (atomic saves).
    pub(crate) bundle: Bundle,
    /// Loaded document.
    pub(crate) project: Project,
    /// App-data directory (library, bundled assets).
    pub(crate) app_data: PathBuf,
}

impl Ctx {
    /// Loads the project named by `--project` (or the library default).
    pub(crate) fn load(globals: &Globals) -> Result<Self, CliError> {
        let app_data = globals.app_data_dir();
        let root = resolve_project_root(&app_data, globals.project.as_deref())?;
        Self::load_at(root, app_data)
    }

    /// Loads the bundle at an explicit root.
    pub(crate) fn load_at(root: PathBuf, app_data: PathBuf) -> Result<Self, CliError> {
        let bundle = Bundle::open(&root).map_err(|e| error(format!("{e}")))?;
        let project = bundle.load().map_err(|e| error(format!("{e}")))?;
        Ok(Self {
            root,
            bundle,
            project,
            app_data,
        })
    }

    /// The document as a shared snapshot for pure `ezdit-model` ops.
    #[must_use]
    pub(crate) fn arc(&self) -> Arc<Project> {
        Arc::new(self.project.clone())
    }

    /// Persists `project` atomically, refreshes the library index, and adopts it.
    pub(crate) fn save(&mut self, project: Project) -> Result<(), CliError> {
        self.bundle
            .save(&project)
            .map_err(|e| error(format!("{e}")))?;
        self.project = project;
        record_in_library(&self.app_data, &self.project, &self.root);
        Ok(())
    }

    /// Saves the result of a pure op; `true` when the document actually changed.
    pub(crate) fn save_arc(
        &mut self,
        before: &Arc<Project>,
        next: Arc<Project>,
    ) -> Result<bool, CliError> {
        if Arc::ptr_eq(before, &next) {
            return Ok(false);
        }
        let changed = (*next).clone();
        self.save(changed)?;
        Ok(true)
    }

    /// Bundle paths for telemetry/media lookups.
    #[must_use]
    pub(crate) fn paths(&self) -> ezdit_storage::BundlePaths {
        self.bundle.paths().clone()
    }
}

/// Records a save in the library index (best effort: the bundle is authoritative).
pub(crate) fn record_in_library(app_data: &Path, project: &Project, root: &Path) {
    if let Ok(mut library) = LibraryStore::open(app_data) {
        library.record_saved(project, root, None);
        library.mark_opened(&project.id);
        if let Err(e) = library.save() {
            tracing::warn!(%e, "could not update the project library index");
        }
    }
}

/// Opens the library index for `app_data`.
pub(crate) fn open_library(app_data: &Path) -> Result<LibraryStore, CliError> {
    LibraryStore::open(app_data).map_err(|e| error(format!("{e}")))
}

/// Resolves a project reference to a bundle root.
///
/// Accepts a bundle directory, a `project.json` file, a library project id,
/// or a library project name. With no reference, falls back to the library's
/// last-opened project, then its newest entry, then the newest bundle under
/// `<app-data>/projects/`.
pub(crate) fn resolve_project_root(
    app_data: &Path,
    reference: Option<&str>,
) -> Result<PathBuf, CliError> {
    if let Some(reference) = reference.map(str::trim).filter(|value| !value.is_empty()) {
        let path = Path::new(reference);
        if path.is_dir() && Bundle::exists(path) {
            return Ok(path.to_path_buf());
        }
        if path.is_file()
            && path.file_name().is_some_and(|name| name == "project.json")
            && let Some(parent) = path.parent()
        {
            return Ok(parent.to_path_buf());
        }
        if path.exists() {
            return Err(error(format!(
                "{} is not a project bundle; pass a .ezdit folder or a library project name",
                path.display()
            )));
        }
        let library = open_library(app_data)?;
        let matches: Vec<&ezdit_storage::LibraryEntry> = library
            .index()
            .entries
            .iter()
            .filter(|entry| {
                entry.id.as_str() == reference
                    || entry.name == reference
                    || entry.path.to_string_lossy() == reference
            })
            .collect();
        if matches.len() > 1 {
            return Err(error(format!(
                "project `{reference}` is ambiguous; pass a project id or bundle path instead"
            )));
        }
        if let Some(entry) = matches.first()
            && entry.path.is_dir()
        {
            return Ok(entry.path.clone());
        }
        return Err(error(format!(
            "no project `{reference}` was found; run `screenfast project list` or pass a .ezdit bundle path with --project"
        )));
    }

    let library = open_library(app_data)?;
    if let Some(last) = library.last_opened()
        && let Some(entry) = library
            .index()
            .entries
            .iter()
            .find(|entry| &entry.id == last)
        && entry.path.is_dir()
    {
        return Ok(entry.path.clone());
    }
    for entry in library.newest_first() {
        if entry.path.is_dir() && Bundle::exists(&entry.path) {
            return Ok(entry.path.clone());
        }
    }
    if let Some(root) = newest_scanned_bundle(app_data) {
        return Ok(root);
    }
    Err(error(
        "no project specified and the library is empty; pass --project <path|id|name> or run `screenfast project create <name>`",
    ))
}

/// Finds the most recently modified bundle under `<app-data>/projects/`.
#[must_use]
pub(crate) fn newest_scanned_bundle(app_data: &Path) -> Option<PathBuf> {
    let root = crate::engines::projects_root(app_data);
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = std::fs::read_dir(&root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && Bundle::exists(&path) {
            let modified = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(time, _)| modified > *time) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, path)| path)
}

/// One command's dual output: concise human text plus structured JSON.
pub(crate) struct Outcome {
    /// Human-readable output.
    pub(crate) human: String,
    /// Machine-readable output for `--json`.
    pub(crate) json: Value,
}

impl Outcome {
    /// Builds an outcome from both renderings.
    #[must_use]
    pub(crate) fn new(human: impl Into<String>, json: Value) -> Self {
        Self {
            human: human.into(),
            json,
        }
    }
}

/// The result of running the CLI in-process (used by `main` and tests).
pub struct CliRun {
    /// Process exit code: 0 ok, 1 error, 2 usage.
    pub code: i32,
    /// Stdout payload.
    pub stdout: String,
    /// Stderr payload.
    pub stderr: String,
}

/// Returns `true` when `argv` (including program name) selects CLI mode.
///
/// No arguments, Rune dev flags (`--snap`/`--tree`/`--script`), and a leading
/// `.ezdit` bundle path keep the existing GUI behaviour.
#[must_use]
pub fn should_run_cli(argv: &[String]) -> bool {
    let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    if args.is_empty() {
        return false;
    }
    let mut index = 0_usize;
    while index < args.len() {
        let arg = args[index];
        match arg {
            "--snap" | "--tree" | "--script" => return false,
            "--help" | "-h" | "--version" | "-V" => return true,
            // Global value flags: their value is a path/name, never a subcommand.
            "--project" | "--app-data" => {
                index += 2;
                continue;
            }
            _ if SUBCOMMANDS.contains(&arg) => return true,
            _ if arg.starts_with("--project=") || arg.starts_with("--app-data=") => {
                index += 1;
                continue;
            }
            _ if arg.starts_with('-') => {
                // Any other flag: assume boolean for dispatch purposes and keep scanning.
                index += 1;
                continue;
            }
            // First bare word that is not a subcommand: an existing path (or a
            // `.ezdit` bundle path) opens the GUI; anything else is an unknown
            // CLI command and gets a usage error instead of a hanging GUI launch.
            _ => {
                return !arg.ends_with(".ezdit") && !Path::new(arg).exists();
            }
        }
    }
    // Only flags were given (e.g. `--json` alone): treat as CLI usage surface.
    true
}

/// Runs the CLI for `argv` (including program name) capturing output.
#[must_use]
pub fn run_cli(argv: &[String]) -> CliRun {
    match run_inner(argv) {
        Ok((code, stdout, stderr)) => CliRun {
            code,
            stdout,
            stderr,
        },
        Err((code, stderr)) => CliRun {
            code,
            stdout: String::new(),
            stderr,
        },
    }
}

/// Runs the CLI and prints its captured output; returns the process exit code.
///
pub fn main_entry(argv: &[String]) -> i32 {
    let run = run_cli(argv);
    if !run.stdout.is_empty() {
        print!("{}", run.stdout);
    }
    if !run.stderr.is_empty() {
        eprint!("{}", run.stderr);
    }
    run.code
}

fn run_inner(argv: &[String]) -> Result<(i32, String, String), (i32, String)> {
    let tokens: Vec<String> = argv.iter().skip(1).cloned().collect();
    let (globals, rest) = extract_globals(&tokens)?;

    // Help / version anywhere at the top level.
    if rest.iter().any(|t| t == "--help" || t == "-h") {
        let json_text = globals
            .json
            .then(|| serde_json::to_string_pretty(&json!({"help": HELP_TEXT})).unwrap_or_default());
        return Ok((
            0,
            match json_text {
                Some(text) => format!("{text}\n"),
                None => HELP_TEXT.to_owned(),
            },
            String::new(),
        ));
    }
    if rest.iter().any(|t| t == "--version" || t == "-V") {
        let version = env!("CARGO_PKG_VERSION");
        let stdout = if globals.json {
            format!("{}\n", json!({"name": "screenfast", "version": version}))
        } else {
            format!("screenfast {version}\n")
        };
        return Ok((0, stdout, String::new()));
    }

    match dispatch(&globals, &rest) {
        Ok(outcome) => {
            let stdout = if globals.json {
                match serde_json::to_string_pretty(&outcome.json) {
                    Ok(text) => format!("{text}\n"),
                    Err(e) => {
                        return Err((1, format_error_json(&globals, &error(e.to_string()))));
                    }
                }
            } else if outcome.human.is_empty() {
                String::new()
            } else if outcome.human.ends_with('\n') {
                outcome.human
            } else {
                format!("{}\n", outcome.human)
            };
            Ok((0, stdout, String::new()))
        }
        Err(e) => Err((e.exit_code(), format_error(&globals, &e))),
    }
}

fn format_error(globals: &Globals, e: &CliError) -> String {
    if globals.json {
        format_error_json(globals, e)
    } else {
        format!("error: {}\n", e.message())
    }
}

fn format_error_json(_globals: &Globals, e: &CliError) -> String {
    let value = json!({"ok": false, "error": e.message(), "code": e.code()});
    match serde_json::to_string_pretty(&value) {
        Ok(text) => format!("{text}\n"),
        Err(_) => format!("error: {}\n", e.message()),
    }
}

/// Extracts `--json`, `--project`, and `--app-data` from anywhere in `tokens`.
fn extract_globals(tokens: &[String]) -> Result<(Globals, Vec<String>), (i32, String)> {
    let mut globals = Globals {
        json: false,
        project: None,
        app_data: None,
    };
    let mut rest: Vec<String> = Vec::with_capacity(tokens.len());
    let mut index = 0_usize;
    while index < tokens.len() {
        let token = &tokens[index];
        if token == "--json" {
            globals.json = true;
            index += 1;
        } else if token == "--project" || token == "--app-data" {
            let name = &token[2..];
            let Some(value) = tokens.get(index + 1).filter(|v| !v.starts_with("--")) else {
                let e = usage(format!(
                    "--{name} needs a value; run `screenfast --help` for usage"
                ));
                return Err((e.exit_code(), format_error_for_extract(&globals, &e)));
            };
            if name == "project" {
                globals.project = Some(value.clone());
            } else {
                globals.app_data = Some(PathBuf::from(value));
            }
            index += 2;
        } else if let Some(value) = token.strip_prefix("--project=") {
            globals.project = Some(value.to_owned());
            index += 1;
        } else if let Some(value) = token.strip_prefix("--app-data=") {
            globals.app_data = Some(PathBuf::from(value));
            index += 1;
        } else {
            rest.push(token.clone());
            index += 1;
        }
    }
    Ok((globals, rest))
}

fn format_error_for_extract(globals: &Globals, e: &CliError) -> String {
    format_error(globals, e)
}

fn dispatch(globals: &Globals, rest: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = rest.first() else {
        return Err(usage(
            "no command given; run `screenfast --help` for usage (or launch screenfast with no arguments for the GUI)",
        ));
    };
    let tail = &rest[1..];
    match command.as_str() {
        "project" => project::run(globals, tail),
        "media" => media::run(globals, tail),
        "track" => timeline::run_track(globals, tail),
        "clip" => timeline::run_clip(globals, tail),
        "canvas" => effects::run_canvas(globals, tail),
        "zoom" => effects::run_zoom(globals, tail),
        "blur" => effects::run_blur(globals, tail),
        "cursor" => effects::run_cursor(globals, tail),
        "audio" => effects::run_audio(globals, tail),
        "captions" => text::run_captions(globals, tail),
        "keys" => text::run_keys(globals, tail),
        "export" => export::run(globals, tail),
        "record" => record::run(globals, tail),
        other => Err(usage(format!(
            "unknown command `{other}`; run `screenfast --help` for usage"
        ))),
    }
}

/// Serializes an enum with its schema (camelCase) name.
#[must_use]
pub(crate) fn enum_str<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).map_or_else(
        |_| String::new(),
        |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned),
    )
}

/// JSON for one clip, with its owning track.
#[must_use]
pub(crate) fn clip_json(track: &Track, clip: &Clip) -> Value {
    let speed = clip
        .extra
        .get("speed")
        .and_then(Value::as_f64)
        .unwrap_or(1.0);
    json!({
        "id": clip.id.as_str(),
        "name": clip.name,
        "kind": enum_str(&clip.kind),
        "trackId": track.id.as_str(),
        "trackKind": enum_str(&track.kind),
        "start": clip.start,
        "duration": clip.duration,
        "end": clip.start + clip.duration,
        "sourceIn": clip.source_in,
        "mediaId": clip.media_id.as_ref().map(|id| id.as_str()),
        "volume": clip.volume,
        "muted": clip.muted,
        "speed": speed,
        "fadeIn": clip.fade_in,
        "fadeOut": clip.fade_out,
        "videoFadeIn": clip.video_fade_in,
        "videoFadeOut": clip.video_fade_out,
        "transform": {
            "x": clip.transform.x,
            "y": clip.transform.y,
            "width": clip.transform.width,
            "height": clip.transform.height,
            "scale": clip.transform.scale,
            "rotation": clip.transform.rotation,
            "opacity": clip.transform.opacity,
            "radius": clip.transform.radius,
        },
        "effects": {
            "cursor": clip.effects.cursor,
            "cursorStyle": clip.effects.cursor_style.map(|s| enum_str(&s)),
            "cursorSize": clip.effects.cursor_size,
            "cursorIdleHide": clip.effects.cursor_idle_hide,
            "motionBlur": clip.effects.motion_blur,
            "matte": clip.effects.matte,
            "matteSoftness": clip.effects.matte_softness,
        },
        "shadow": serde_json::to_value(clip.shadow).unwrap_or(Value::Null),
        "mask": serde_json::to_value(&clip.mask).unwrap_or(Value::Null),
        "frame": serde_json::to_value(&clip.frame).unwrap_or(Value::Null),
        "crop": serde_json::to_value(clip.crop).unwrap_or(Value::Null),
        "extra": clip.extra.clone(),
    })
}

/// JSON for one track (clips abbreviated to their JSON forms).
#[must_use]
pub(crate) fn track_json(track: &Track) -> Value {
    json!({
        "id": track.id.as_str(),
        "kind": enum_str(&track.kind),
        "name": track.name,
        "muted": track.muted,
        "locked": track.locked,
        "clipCount": track.clips.len(),
        "clips": track.clips.iter().map(|clip| clip_json(track, clip)).collect::<Vec<_>>(),
    })
}

/// JSON for one persisted media asset.
#[must_use]
pub(crate) fn asset_json(asset: &ezdit_model::ProjectAsset) -> Value {
    json!({
        "id": asset.id.as_str(),
        "name": asset.name,
        "relPath": asset.rel_path,
        "absPath": asset.abs_path,
        "fingerprint": asset.fingerprint,
        "metadata": serde_json::to_value(&asset.metadata).unwrap_or(Value::Null),
    })
}

/// Reads a settings object previous CLI writes stored under `key` in `extra`.
#[must_use]
pub(crate) fn extra_object(project: &Project, key: &str) -> Option<serde_json::Map<String, Value>> {
    project.extra.get(key).and_then(Value::as_object).cloned()
}

/// Stores a settings object under `key`, returning whether it changed.
pub(crate) fn put_extra_object(project: &mut Project, key: &str, value: Value) -> bool {
    let previous = project.extra.get(key).cloned();
    if previous.as_ref() == Some(&value) {
        return false;
    }
    project.extra.insert(key.to_owned(), value);
    true
}

/// Reads an `f64` field from a settings object.
#[must_use]
pub(crate) fn obj_f64(map: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key)
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
}

/// Reads a `bool` field from a settings object.
#[must_use]
pub(crate) fn obj_bool(map: &serde_json::Map<String, Value>, key: &str) -> Option<bool> {
    map.get(key).and_then(Value::as_bool)
}

/// Reads a `String` field from a settings object.
#[must_use]
pub(crate) fn obj_string(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Finds a clip and its track, or a runtime error.
pub(crate) fn require_clip<'a>(
    project: &'a Project,
    clip_id: &str,
) -> Result<(&'a Track, &'a Clip), CliError> {
    let id = ezdit_core::ClipId::from(clip_id);
    let Some(track) = project.find_track_of_clip(&id) else {
        return Err(error(format!(
            "no clip `{clip_id}` exists in this project; run `screenfast clip list`"
        )));
    };
    let clip = project
        .find_clip(&id)
        .ok_or_else(|| error(format!("no clip `{clip_id}` exists in this project")))?;
    Ok((track, clip))
}

/// Finds a track, or a runtime error.
pub(crate) fn require_track<'a>(
    project: &'a Project,
    track_id: &str,
) -> Result<&'a Track, CliError> {
    project
        .tracks
        .iter()
        .find(|track| track.id.as_str() == track_id)
        .ok_or_else(|| {
            error(format!(
                "no track `{track_id}` exists; run `screenfast track list`"
            ))
        })
}

/// Counts clips across the project.
#[must_use]
pub(crate) fn clip_count(project: &Project) -> usize {
    project.tracks.iter().map(|track| track.clips.len()).sum()
}

/// Comprehensive `--help` text.
pub(crate) const HELP_TEXT: &str = "\
screenfast — ScreenFast desktop editor, headless CLI

Usage:
  screenfast <command> [arguments] [--json] [--project <path|id|name>] [--app-data <dir>]
  screenfast --help | --version
  screenfast                       (no arguments: launches the GUI)
  screenfast <bundle.ezdit>        (opens the GUI on a project)

Global options (accepted anywhere):
  --json                    Machine-readable JSON on stdout (errors are JSON on stderr)
  --project <p>             .ezdit bundle path, library project id, or project name
  --app-data <dir>          App-data dir holding the library (default: platform app data)
  Exit codes: 0 ok, 1 error, 2 usage

Commands:
  project list
  project create <name> [--path <dir>] [--width 1920] [--height 1080] [--fps 60]
  project info [--project <p>]
  project rename <new-name> [--project <p>]
  project delete <project> --yes
  project dump [--project <p>]

  media import <file> [--project <p>] [--track <id>] [--at <sec>] [--no-place]
  media youtube <url> [--audio|--video] [--place] [--project <p>] [--track <id>] [--at <sec>]
  media list [--project <p>]
  media remove <asset-id> [--project <p>]
  media probe <file>

  track list [--project <p>]
  track add <video|audio|webcam|sfx> [--name <n>] [--project <p>]
  track remove <track-id> [--project <p>]
  track set <track-id> [--mute true|false] [--lock true|false] [--name <n>] [--project <p>]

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

  canvas get [--project <p>]
  canvas set [--aspect 16:9|9:16|1:1|4:3] [--width <px>] [--height <px>] [--fps <f>] [--project <p>]
  canvas background [--kind solid|gradient|animated|image|video] [--color <#hex>] [--from <#hex>] [--to <#hex>]
                    [--preset <name>] [--asset <id-or-path>] [--padding <px>] [--blur <f>] [--project <p>]
  canvas presets

  zoom list [--project <p>]
  zoom add --start <sec> --end <sec> [--scale <f>] [--x <0..1>] [--y <0..1>] [--project <p>]
  zoom update <zoom-id> [--start <sec>] [--end <sec>] [--scale <f>] [--x <0..1>] [--y <0..1>] [--project <p>]
  zoom remove <zoom-id> [--project <p>]
  zoom auto [--project <p>]
  zoom settings [--enabled true|false] [--default-scale <f>] [--spotlight true|false] [--motion-blur <f>] [--project <p>]

  blur list [--project <p>]
  blur add --start <sec> --end <sec> --x <0..1> --y <0..1> --width <0..1> --height <0..1>
           [--intensity <f>] [--style gaussian|pixelate|solid] [--project <p>]
  blur update <blur-id> [--start <sec>] [--end <sec>] [--x <0..1>] [--y <0..1>] [--width <0..1>] [--height <0..1>]
            [--intensity <f>] [--style <s>] [--project <p>]
  blur remove <blur-id> [--project <p>]

  cursor get [--project <p>]
  cursor set [--enabled true|false] [--style precise|soft|outline] [--size <f>] [--smoothing <f>]
             [--click-highlight true|false] [--hide-idle true|false|<sec>] [--motion-blur <f>] [--project <p>]

  audio get [--project <p>]
  audio set [--master-volume <f>] [--click-volume <f>] [--click-mute true|false]
            [--typing-volume <f>] [--typing-mute true|false] [--project <p>]
  audio sfx-generate [--project <p>]

  captions list [--project <p>]
  captions add --start <sec> --end <sec> --text <str> [--project <p>]
  captions update <cue-id> [--start <sec>] [--end <sec>] [--text <str>] [--project <p>]
  captions remove <cue-id> [--project <p>]
  captions generate [--language <lang>] [--project <p>]
  captions style [--font sans|serif|mono] [--size <px>] [--position tl|tc|tr|ml|c|mr|bl|bc|br]
                 [--highlight-word true|false] [--project <p>]
  captions export-srt <output.srt> [--project <p>]
  captions export-vtt <output.vtt> [--project <p>]

  keys list [--project <p>]
  keys add --start <sec> --end <sec> --label <str> [--project <p>]
  keys remove <key-id> [--project <p>]
  keys generate [--project <p>]
  keys style [--enabled true|false] [--position tl|tc|tr|ml|c|mr|bl|bc|br] [--size <f>] [--opacity <f>] [--project <p>]

  export probe [--json]
  export run [--project <p>] --output <file> [--format auto|mp4|webm|gif]
             [--preset 1080p|720p|4k|vertical|square|gif] [--width <px>] [--height <px>] [--fps <f>]
             [--quality low|medium|high|lossless] [--hw auto|hardware|software] [--captions-srt] [--json]
  export --project <p> --output <file> ...            (shorthand for `export run`)

  record devices [--json]
  record hex-status [--json]

Examples:
  screenfast project create \"Launch demo\" --json
  screenfast --project \"Launch demo\" media import take.mp4 --at 0 --json
  screenfast --project ./Launch.ezdit clip set <clip-id> --speed 1.5 --volume 0.8
  screenfast --project <id> captions add --start 1 --end 3 --text \"Hello world\"
  screenfast --project <id> export run --output out.mp4 --preset 1080p --quality high --json
  screenfast record devices --json
";

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn gui_paths_stay_gui_and_cli_paths_go_cli() {
        assert!(!should_run_cli(&tokens(&["screenfast"])));
        assert!(!should_run_cli(&tokens(&[
            "screenfast",
            "--snap",
            "/tmp/x.png"
        ])));
        assert!(!should_run_cli(&tokens(&[
            "screenfast",
            "--tree",
            "/tmp/t.json"
        ])));
        assert!(!should_run_cli(&tokens(&["screenfast", "/tmp/Demo.ezdit"])));
        // Unknown bare words are CLI usage errors, not GUI launches.
        assert!(should_run_cli(&tokens(&["screenfast", "bogus"])));
        assert!(should_run_cli(&tokens(&["screenfast", "--help"])));
        assert!(should_run_cli(&tokens(&["screenfast", "--version"])));
        assert!(should_run_cli(&tokens(&["screenfast", "project", "list"])));
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "--json",
            "project",
            "list"
        ])));
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "export",
            "--output",
            "x.mp4"
        ])));
        // Flag values before the subcommand must not be mistaken for a bundle path.
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            "/tmp/appdata",
            "project",
            "create",
            "Dbg"
        ])));
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            "/tmp/appdata",
            "--project",
            "Dbg",
            "clip",
            "list"
        ])));
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "--project=/tmp/Demo.ezdit",
            "clip",
            "list"
        ])));
        assert!(should_run_cli(&tokens(&[
            "screenfast",
            "--project",
            "/tmp/Demo.ezdit",
            "--json",
            "export",
            "probe"
        ])));
    }

    #[test]
    fn help_and_version_exit_zero() {
        let help = run_cli(&tokens(&["screenfast", "--help"]));
        assert_eq!(help.code, 0);
        assert!(help.stdout.contains("project create"));

        let version = run_cli(&tokens(&["screenfast", "--version", "--json"]));
        assert_eq!(version.code, 0);
        let parsed: Value = serde_json::from_str(&version.stdout).unwrap();
        assert_eq!(parsed["name"], "screenfast");
    }

    #[test]
    fn unknown_command_is_a_usage_error_with_json_envelope() {
        let run = run_cli(&tokens(&["screenfast", "bogus", "--json"]));
        assert_eq!(run.code, 2);
        let parsed: Value = serde_json::from_str(&run.stderr).unwrap();
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["code"], "usage");
    }

    #[test]
    fn missing_command_is_usage() {
        let run = run_cli(&tokens(&["screenfast", "--json"]));
        assert_eq!(run.code, 2);
    }
}
