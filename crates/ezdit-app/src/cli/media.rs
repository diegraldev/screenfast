//! `screenfast media …` commands.

use std::path::{Path, PathBuf};

use ezdit_core::AssetId;
use ezdit_media::MediaProvider;
use ezdit_model::{MediaKind, ProjectAsset};
use ezdit_storage::{FileRegistry, delete_managed_file};
use serde_json::{Value, json};

use super::parse;
use super::parse::{Args, CliError, usage};
use super::{Ctx, Globals, Outcome, asset_json, error};

/// Dispatches the `media` subcommand.
pub(crate) fn run(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`media` needs a subcommand: import, youtube, list, remove, probe",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "import" => import(globals, &args),
        "youtube" => youtube(globals, &args),
        "list" => list(globals, &args),
        "remove" => remove(globals, &args),
        "probe" => probe(&args),
        other => Err(usage(format!(
            "unknown media subcommand `{other}`; expected import, youtube, list, remove, probe"
        ))),
    }
}

fn probe(args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<file>")?;
    let path = PathBuf::from(&args.positionals[0]);
    let (value, human, _warning) = probe_path(&path)?;
    Ok(Outcome::new(human, value))
}

/// Probes one file; returns (JSON, human, probe-fallback warning).
fn probe_path(path: &Path) -> Result<(Value, String, Option<String>), CliError> {
    let engine = ezdit_media::MediaEngine::new(ezdit_media::MediaEngineOptions::default());
    match engine.probe(path) {
        Ok(metadata) => {
            let value = json!({
                "path": path.to_string_lossy(),
                "kind": super::enum_str(&metadata.kind),
                "duration": metadata.duration,
                "width": metadata.width,
                "height": metadata.height,
                "fps": metadata.fps,
                "videoCodec": metadata.video_codec,
                "audioCodec": metadata.audio_codec,
                "hasVideo": metadata.has_video,
                "hasAudio": metadata.has_audio,
                "rotation": metadata.rotation,
                "sampleRate": metadata.sample_rate,
                "channels": metadata.channels,
                "bitrate": metadata.bitrate,
                "fileSize": metadata.file_size,
                "mimeType": metadata.mime_type,
            });
            let human = format!(
                "{}: {} {}x{} · {:.2}s · video {:?} · audio {:?}",
                path.display(),
                super::enum_str(&metadata.kind),
                metadata.width,
                metadata.height,
                metadata.duration,
                metadata.video_codec,
                metadata.audio_codec,
            );
            Ok((value, human, None))
        }
        Err(e) => Err(error(format!("could not probe {}: {e}", path.display()))),
    }
}

/// Extension-based fallback metadata (used only when FFmpeg cannot probe the
/// file, e.g. a still being copied before codecs are available).
fn fallback_metadata(path: &Path) -> ezdit_model::AssetMetadata {
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let (kind, mime): (MediaKind, &str) = match extension.as_str() {
        "mp3" => (MediaKind::Audio, "audio/mpeg"),
        "m4a" => (MediaKind::Audio, "audio/mp4"),
        "aac" => (MediaKind::Audio, "audio/aac"),
        "wav" => (MediaKind::Audio, "audio/wav"),
        "flac" => (MediaKind::Audio, "audio/flac"),
        "ogg" => (MediaKind::Audio, "audio/ogg"),
        "png" => (MediaKind::Image, "image/png"),
        "jpg" | "jpeg" => (MediaKind::Image, "image/jpeg"),
        "webp" => (MediaKind::Image, "image/webp"),
        "gif" => (MediaKind::Image, "image/gif"),
        _ => (MediaKind::Video, "video/mp4"),
    };
    let file_size = std::fs::metadata(path).map_or(0, |meta| meta.len());
    ezdit_model::AssetMetadata {
        kind,
        duration: 0.0,
        width: 0,
        height: 0,
        fps: None,
        video_codec: None,
        audio_codec: None,
        has_video: kind != MediaKind::Audio,
        has_audio: kind != MediaKind::Image,
        rotation: 0,
        sample_rate: None,
        channels: None,
        bitrate: None,
        file_size,
        mime_type: mime.to_owned(),
    }
}

fn import(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<file>")?;
    let source = PathBuf::from(&args.positionals[0]);
    if !source.is_file() {
        return Err(error(format!(
            "{} is missing; it may have been moved or deleted",
            source.display()
        )));
    }
    let at_flag = parse::opt_f64(args, "at")?;
    let mut ctx = Ctx::load(globals)?;
    import_loaded(
        &mut ctx,
        &source,
        !args.has("no-place"),
        args.get("track"),
        at_flag,
    )
}

/// Probes, registers and (optionally) places one file in an already-loaded project.
/// Shared by `media import` and `media youtube` so both land identically.
fn import_loaded(
    ctx: &mut Ctx,
    source: &Path,
    place: bool,
    track: Option<&str>,
    at_flag: Option<f64>,
) -> Result<Outcome, CliError> {
    if let Some(track_id) = track {
        super::require_track(&ctx.project, track_id)?;
    }

    // Probe first (FFmpeg), fall back to extension metadata with a warning.
    let (metadata, probe_warning) = match probe_path(source) {
        Ok((value, _, _)) => {
            let probed = serde_json::from_value::<ezdit_model::AssetMetadata>(json!({
                "kind": value["kind"],
                "duration": value["duration"],
                "width": value["width"],
                "height": value["height"],
                "fps": value["fps"],
                "videoCodec": value["videoCodec"],
                "audioCodec": value["audioCodec"],
                "hasVideo": value["hasVideo"],
                "hasAudio": value["hasAudio"],
                "rotation": value["rotation"],
                "sampleRate": value["sampleRate"],
                "channels": value["channels"],
                "bitrate": value["bitrate"],
                "fileSize": value["fileSize"],
                "mimeType": value["mimeType"],
            }))
            .unwrap_or_else(|_| fallback_metadata(source));
            (probed, None)
        }
        Err(probe_error) => (
            fallback_metadata(source),
            Some(probe_error.message().to_owned()),
        ),
    };

    let asset_id = AssetId::from(ezdit_model::fresh_id());
    let mut registry = FileRegistry::from_project(ctx.paths(), &ctx.project);
    let mut record = registry
        .register_asset(asset_id.clone(), source, true)
        .map_err(|e| error(format!("{e}")))?;
    record.metadata = metadata.clone();
    // apply_to writes the registry back; re-insert the probed record.
    {
        let assets = registry.assets().to_vec();
        let mut next = ctx.project.clone();
        let list = next.assets.get_or_insert_with(Vec::new);
        list.retain(|entry| entry.id != asset_id);
        for entry in assets {
            if entry.id == asset_id {
                list.push(record.clone());
            } else {
                list.push(entry);
            }
        }
        ctx.project = next;
    }

    let mut placed_clip: Option<Value> = None;
    let mut placed_track: Option<String> = None;
    if place {
        let at = at_flag.unwrap_or_else(|| {
            ctx.project
                .clips()
                .map(|clip| clip.start + clip.duration)
                .fold(0.0_f64, f64::max)
        });
        let placement = ezdit_editor::placement::PlacementAsset {
            start_offset: 0.0,
            id: asset_id.clone(),
            name: record.name.clone(),
            kind: metadata.kind,
            clip_kind: None,
            duration: (metadata.duration > 0.0).then_some(metadata.duration),
            width: (metadata.width > 0).then_some(metadata.width),
            height: (metadata.height > 0).then_some(metadata.height),
            volume: None,
        };
        let result = if let Some(track_id) = track {
            let track = ezdit_core::TrackId::from(track_id);
            let clip = ezdit_editor::placement::create_clip_for_asset(
                &placement,
                &ezdit_editor::placement::PlacementOptions {
                    at,
                    canvas: ctx.project.canvas,
                    track_id: Some(track.clone()),
                },
                at,
            );
            let arc = ctx.arc();
            let next = ezdit_model::ops::add_clip(&arc, &track, clip);
            let placed_id = next
                .tracks
                .iter()
                .flat_map(|t| t.clips.iter())
                .find(|clip| clip.media_id.as_deref() == Some(&asset_id))
                .map(|clip| clip.id.clone());
            placed_id.map(|clip_id| ((*next).clone(), clip_id, track))
        } else {
            match ezdit_editor::placement::insert_media_asset(
                &ctx.project,
                &placement,
                &ezdit_editor::placement::PlacementOptions {
                    at,
                    canvas: ctx.project.canvas,
                    track_id: None,
                },
            ) {
                Some(placed) => Some((placed.project, placed.clip_id, placed.track_id)),
                None => None,
            }
        };
        match result {
            Some((project, clip_id, track_id)) => {
                ctx.project = project;
                placed_track = Some(track_id.as_str().to_owned());
                if let Some(track) = ctx.project.tracks.iter().find(|t| t.id == track_id)
                    && let Some(clip) = track.clips.iter().find(|c| c.id == clip_id)
                {
                    placed_clip = Some(super::clip_json(track, clip));
                }
            }
            None => {
                return Err(error(
                    "there was no room for that clip on the timeline; choose another --at or --track",
                ));
            }
        }
    }

    let root = ctx.root.clone();
    let saved = ctx.project.clone();
    ctx.save(saved)?;
    let record_json = record;
    let _ = root;
    let mut human = format!(
        "Imported `{}` as {}",
        record_json.name,
        record_json.id.as_str()
    );
    if let Some(clip) = &placed_clip {
        human.push_str(&format!(
            " · placed clip {} on track {}",
            clip["id"].as_str().unwrap_or("?"),
            placed_track.as_deref().unwrap_or("?")
        ));
    }
    let mut payload = asset_json(&record_json);
    if let Some(map) = payload.as_object_mut() {
        map.insert("clip".to_owned(), placed_clip.unwrap_or(Value::Null));
        map.insert(
            "trackId".to_owned(),
            placed_track.map(Value::from).unwrap_or(Value::Null),
        );
        map.insert(
            "probeWarning".to_owned(),
            probe_warning.map(Value::from).unwrap_or(Value::Null),
        );
        map.insert("projectId".to_owned(), Value::from(ctx.project.id.as_str()));
        map.insert(
            "projectPath".to_owned(),
            Value::from(ctx.root.to_string_lossy().into_owned()),
        );
    }
    Ok(Outcome::new(human, payload))
}

/// `media youtube <url> [--audio|--video] [--place]`: downloads with `yt-dlp` on
/// demand (the spawn is the availability check — nothing is probed beforehand),
/// moves the file into the project bundle and registers it exactly like
/// `media import`. Defaults to `--video` without placing; `--place` also puts the
/// clip on the timeline.
fn youtube(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    use crate::dialogs::youtube::{Mode, validate_youtube_url};

    args.require_positionals(1, "<url>")?;
    if args.has("audio") && args.has("video") {
        return Err(usage(
            "choose only one of --audio or --video; run `screenfast --help` for usage",
        ));
    }
    let mode = if args.has("audio") {
        Mode::Audio
    } else {
        Mode::Video
    };
    let url = validate_youtube_url(&args.positionals[0]).map_err(usage)?;
    let at_flag = parse::opt_f64(args, "at")?;
    let mut ctx = Ctx::load(globals)?;

    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
    let temp_dir = crate::work::create_youtube_temp_dir().map_err(error)?;
    let run = crate::work::download_youtube(
        None,
        0,
        &url,
        mode,
        &temp_dir,
        &ctx.root.join("media"),
        cancel_rx,
    );
    let watcher = run.watcher;
    let destination = match run.outcome {
        crate::work::YoutubeDownload::Done(path) => path,
        crate::work::YoutubeDownload::Failed(message) => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            drop(cancel_tx);
            if let Some(watcher) = watcher {
                let _ = watcher.join();
            }
            return Err(error(message));
        }
        crate::work::YoutubeDownload::Cancelled => {
            let _ = std::fs::remove_dir_all(&temp_dir);
            drop(cancel_tx);
            if let Some(watcher) = watcher {
                let _ = watcher.join();
            }
            return Err(error("the YouTube download was cancelled"));
        }
    };
    let _ = std::fs::remove_dir_all(&temp_dir);
    drop(cancel_tx);
    if let Some(watcher) = watcher {
        let _ = watcher.join();
    }

    let mut outcome = import_loaded(
        &mut ctx,
        &destination,
        args.has("place"),
        args.get("track"),
        at_flag,
    )?;
    outcome.human = format!("YouTube {}: {}", mode.slug(), outcome.human);
    if let Some(map) = outcome.json.as_object_mut() {
        map.insert("url".to_owned(), Value::from(url.clone()));
        map.insert("mode".to_owned(), Value::from(mode.slug()));
        map.insert("source".to_owned(), Value::from("youtube"));
    }
    Ok(outcome)
}

fn list(globals: &Globals, _args: &Args) -> Result<Outcome, CliError> {
    let ctx = Ctx::load(globals)?;
    let assets: Vec<Value> = ctx
        .project
        .assets
        .clone()
        .unwrap_or_default()
        .iter()
        .map(asset_json)
        .collect();
    let human = if assets.is_empty() {
        "No media in this project yet. Run `screenfast media import <file>` to add some.".to_owned()
    } else {
        assets
            .iter()
            .filter_map(|asset| {
                Some(format!(
                    "{}  {}  {:?} · {:.2}s",
                    asset["id"].as_str()?,
                    asset["name"].as_str()?,
                    asset["metadata"]["kind"].as_str()?,
                    asset["metadata"]["duration"].as_f64()?
                ))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(Outcome::new(
        human,
        json!({"assets": assets, "count": ctx.project.assets.as_deref().unwrap_or_default().len()}),
    ))
}

fn remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<asset-id>")?;
    let asset_id = AssetId::from(args.positionals[0].clone());
    let mut ctx = Ctx::load(globals)?;
    let Some(asset) = ctx
        .project
        .assets
        .clone()
        .unwrap_or_default()
        .into_iter()
        .find(|entry| entry.id == asset_id)
    else {
        return Err(error(format!(
            "no media asset `{}` exists in this project; run `screenfast media list`",
            args.positionals[0]
        )));
    };
    // Remove clips referencing the asset and any background pointing at it.
    let mut removed_clips = 0_usize;
    for track in &mut ctx.project.tracks {
        let before = track.clips.len();
        track
            .clips
            .retain(|clip| clip.media_id.as_deref() != Some(&asset_id));
        removed_clips += before - track.clips.len();
    }
    if ctx.project.background.asset_id.as_deref() == Some(&asset_id) {
        ctx.project.background.asset_id = None;
    }
    if let Some(list) = ctx.project.assets.as_mut() {
        list.retain(|entry| entry.id != asset_id);
    }
    let paths = ctx.paths();
    let deleted_file = delete_managed_file(&paths, &asset).unwrap_or(false);
    ctx.project.updated_at = ezdit_model::now_iso8601();
    let saved = ctx.project.clone();
    ctx.save(saved)?;
    Ok(Outcome::new(
        format!(
            "Removed asset `{}` ({} clip(s) removed, bundled file {})",
            asset_id,
            removed_clips,
            if deleted_file {
                "deleted"
            } else {
                "kept/linked"
            }
        ),
        json!({
            "id": asset_id.as_str(),
            "removed": true,
            "removedClips": removed_clips,
            "deletedFile": deleted_file,
            "projectId": ctx.project.id.as_str(),
        }),
    ))
}

/// Builds a persisted asset record from a probed file (used by canvas backgrounds).
pub(crate) fn probed_asset_record(
    path: &Path,
    asset_id: AssetId,
) -> Result<ProjectAsset, CliError> {
    let (metadata, _) = match probe_path(path) {
        Ok((value, _, _)) => {
            let probed = serde_json::from_value::<ezdit_model::AssetMetadata>(json!({
                "kind": value["kind"],
                "duration": value["duration"],
                "width": value["width"],
                "height": value["height"],
                "fps": value["fps"],
                "videoCodec": value["videoCodec"],
                "audioCodec": value["audioCodec"],
                "hasVideo": value["hasVideo"],
                "hasAudio": value["hasAudio"],
                "rotation": value["rotation"],
                "sampleRate": value["sampleRate"],
                "channels": value["channels"],
                "bitrate": value["bitrate"],
                "fileSize": value["fileSize"],
                "mimeType": value["mimeType"],
            }))
            .unwrap_or_else(|_| fallback_metadata(path));
            (probed, ())
        }
        Err(_) => (fallback_metadata(path), ()),
    };
    Ok(ProjectAsset {
        id: asset_id,
        name: path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
        rel_path: None,
        abs_path: None,
        fingerprint: String::new(),
        metadata,
        extra: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn setup(dir: &tempfile::TempDir) -> String {
        let app_data = dir.path().join("appdata");
        let run = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Media Demo",
        ]));
        assert_eq!(run.code, 0, "{}", run.stderr);
        let json: Value = serde_json::from_str(&run.stdout).unwrap();
        json["path"].as_str().unwrap().to_owned()
    }

    #[test]
    fn import_places_lists_and_removes() {
        let dir = tempfile::tempdir().unwrap();
        let root = setup(&dir);
        let app_data = dir.path().join("appdata");
        let source = dir.path().join("clip.mp4");
        std::fs::write(
            &source,
            b"not a real video but import must still register it",
        )
        .unwrap();

        let imported = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "media",
            "import",
            source.to_str().unwrap(),
            "--at",
            "0",
        ]));
        assert_eq!(imported.code, 0, "{}", imported.stderr);
        let imported_json: Value = serde_json::from_str(&imported.stdout).unwrap();
        let asset_id = imported_json["id"].as_str().unwrap().to_owned();
        assert!(!asset_id.is_empty());
        assert!(imported_json["clip"]["id"].is_string());

        let clips = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "clip",
            "list",
        ]));
        assert_eq!(clips.code, 0, "{}", clips.stderr);
        let clips_json: Value = serde_json::from_str(&clips.stdout).unwrap();
        assert_eq!(clips_json["count"], 1);

        let list = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "media",
            "list",
        ]));
        assert_eq!(list.code, 0);
        let list_json: Value = serde_json::from_str(&list.stdout).unwrap();
        assert_eq!(list_json["count"], 1);

        let removed = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "media",
            "remove",
            &asset_id,
        ]));
        assert_eq!(removed.code, 0, "{}", removed.stderr);
        let removed_json: Value = serde_json::from_str(&removed.stdout).unwrap();
        assert_eq!(removed_json["removedClips"], 1);

        let after = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "clip",
            "list",
        ]));
        let after_json: Value = serde_json::from_str(&after.stdout).unwrap();
        assert_eq!(after_json["count"], 0);
    }

    #[test]
    fn youtube_rejects_invalid_urls_and_conflicting_modes_as_usage() {
        for tokens_to_try in [
            vec![
                "screenfast",
                "--json",
                "media",
                "youtube",
                "https://vimeo.com/1",
            ],
            vec!["screenfast", "--json", "media", "youtube", "not-a-link"],
            vec!["screenfast", "--json", "media", "youtube"],
        ] {
            let run = run_cli(&tokens(&tokens_to_try));
            assert_eq!(run.code, 2, "{tokens_to_try:?}: {}", run.stderr);
        }
        let both = run_cli(&tokens(&[
            "screenfast",
            "--json",
            "media",
            "youtube",
            "https://youtu.be/dQw4w9WgXcQ",
            "--audio",
            "--video",
        ]));
        assert_eq!(both.code, 2, "{}", both.stderr);
        let parsed: Value = serde_json::from_str(&both.stderr).unwrap();
        assert_eq!(parsed["code"], "usage");
    }

    #[test]
    fn import_missing_file_is_an_error_and_probe_of_missing_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = setup(&dir);
        let missing = dir.path().join("nope.mp4");
        let run = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            dir.path().join("appdata").to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "media",
            "import",
            missing.to_str().unwrap(),
        ]));
        assert_eq!(run.code, 1);

        let probed = run_cli(&tokens(&[
            "screenfast",
            "--json",
            "media",
            "probe",
            missing.to_str().unwrap(),
        ]));
        assert_eq!(probed.code, 1);
    }
}
