//! `screenfast track …` and `screenfast clip …` commands.

use ezdit_core::TrackId;
use ezdit_model::{
    ClipEffects, ClipId, ClipKind, ClipPatch, DeviceFrame, DeviceFrameKind, MaskShape, Shadow,
    TrackKind, TransformPatch, TrimEdge, ops,
};
use serde_json::{Value, json};

use super::parse;
use super::parse::{Args, CliError, usage};
use super::{Ctx, Globals, Outcome, clip_json, error, require_clip, require_track, track_json};

/// Dispatches the `track` subcommand.
pub(crate) fn run_track(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage("`track` needs a subcommand: list, add, remove, set"));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => {
            let ctx = Ctx::load(globals)?;
            let tracks: Vec<Value> = ctx.project.tracks.iter().map(track_json).collect();
            let human = if tracks.is_empty() {
                "No tracks.".to_owned()
            } else {
                tracks
                    .iter()
                    .filter_map(|track| {
                        Some(format!(
                            "{}  [{}] {}  {} clip(s){}",
                            track["id"].as_str()?,
                            track["kind"].as_str()?,
                            track["name"].as_str()?,
                            track["clipCount"].as_u64()?,
                            if track["muted"].as_bool()? {
                                " · muted"
                            } else {
                                ""
                            }
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::new(
                human,
                json!({"tracks": tracks, "count": ctx.project.tracks.len()}),
            ))
        }
        "add" => track_add(globals, &args),
        "remove" => track_remove(globals, &args),
        "set" => track_set(globals, &args),
        other => Err(usage(format!(
            "unknown track subcommand `{other}`; expected list, add, remove, set"
        ))),
    }
}

fn track_add(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<video|audio|webcam|sfx>")?;
    let kind_word = args.positionals[0].to_ascii_lowercase();
    let (kind, default_name) = match kind_word.as_str() {
        "video" => (TrackKind::Video, None),
        "audio" => (TrackKind::Audio, None),
        "webcam" => (TrackKind::Video, Some("Webcam")),
        "sfx" => (TrackKind::Audio, Some("SFX")),
        other => {
            return Err(usage(format!(
                "track kind must be video, audio, webcam or sfx, got `{other}`"
            )));
        }
    };
    let mut ctx = Ctx::load(globals)?;
    let before = ctx.arc();
    let mut next = ops::add_track(&before, kind, None);
    if let Some(name) = args.get("name").map_or(default_name, Some) {
        // Rename the freshly added track.
        let new_ids: Vec<TrackId> = next
            .tracks
            .iter()
            .map(|track| track.id.clone())
            .filter(|id| !before.tracks.iter().any(|track| &track.id == id))
            .collect();
        if let Some(id) = new_ids.first() {
            next = ops::update_track(
                &next,
                id,
                ezdit_model::TrackPatch {
                    name: Some(name.to_owned()),
                    ..Default::default()
                },
            );
        }
    }
    let created: Vec<TrackId> = next
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .filter(|id| !before.tracks.iter().any(|track| &track.id == id))
        .collect();
    let Some(created_id) = created.first() else {
        return Err(error("could not add a track to this project"));
    };
    let track_value = next
        .tracks
        .iter()
        .find(|track| &track.id == created_id)
        .map(track_json)
        .unwrap_or(Value::Null);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Added {} track {} `{}`",
            track_value["kind"].as_str().unwrap_or(&kind_word),
            track_value["id"].as_str().unwrap_or("?"),
            track_value["name"].as_str().unwrap_or("")
        ),
        json!({"track": track_value, "projectId": ctx.project.id.as_str()}),
    ))
}

fn track_remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<track-id>")?;
    let mut ctx = Ctx::load(globals)?;
    require_track(&ctx.project, &args.positionals[0])?;
    let removed_clips = ctx
        .project
        .tracks
        .iter()
        .find(|track| track.id.as_str() == args.positionals[0])
        .map_or(0, |track| track.clips.len());
    ctx.project
        .tracks
        .retain(|track| track.id.as_str() != args.positionals[0]);
    ctx.project.updated_at = ezdit_model::now_iso8601();
    let saved = ctx.project.clone();
    ctx.save(saved)?;
    Ok(Outcome::new(
        format!(
            "Removed track `{}` ({} clip(s))",
            args.positionals[0], removed_clips
        ),
        json!({"id": args.positionals[0], "removed": true, "removedClips": removed_clips}),
    ))
}

fn track_set(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<track-id>")?;
    let mut ctx = Ctx::load(globals)?;
    require_track(&ctx.project, &args.positionals[0])?;
    let patch = ezdit_model::TrackPatch {
        name: args.get("name").map(str::to_owned),
        muted: parse::opt_bool(args, "mute")?,
        locked: parse::opt_bool(args, "lock")?,
    };
    if patch.name.is_none() && patch.muted.is_none() && patch.locked.is_none() {
        return Err(usage(
            "track set needs at least one of --mute, --lock, --name",
        ));
    }
    let before = ctx.arc();
    let id = TrackId::from(args.positionals[0].clone());
    let next = ops::update_track(&before, &id, patch);
    let track_value = next
        .tracks
        .iter()
        .find(|track| track.id == id)
        .map(track_json)
        .unwrap_or(Value::Null);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Track {} updated",
            track_value["id"].as_str().unwrap_or(&args.positionals[0])
        ),
        json!({"track": track_value}),
    ))
}

/// Dispatches the `clip` subcommand.
pub(crate) fn run_clip(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`clip` needs a subcommand: list, move, trim, split, delete, set, fill, center",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => clip_list(globals),
        "move" => clip_move(globals, &args),
        "trim" => clip_trim(globals, &args),
        "split" => clip_split(globals, &args),
        "delete" => clip_delete(globals, &args),
        "set" => clip_set(globals, &args),
        "fill" => clip_fill_center(globals, &args, true),
        "center" => clip_fill_center(globals, &args, false),
        other => Err(usage(format!(
            "unknown clip subcommand `{other}`; expected list, move, trim, split, delete, set, fill, center"
        ))),
    }
}

fn clip_list(globals: &Globals) -> Result<Outcome, CliError> {
    let ctx = Ctx::load(globals)?;
    let mut clips: Vec<Value> = Vec::new();
    for track in &ctx.project.tracks {
        for clip in &track.clips {
            clips.push(clip_json(track, clip));
        }
    }
    let human = if clips.is_empty() {
        "No clips on the timeline. Run `screenfast media import <file>` to add one.".to_owned()
    } else {
        clips
            .iter()
            .filter_map(|clip| {
                Some(format!(
                    "{}  [{}] {}  {:.2}s..{:.2}s  {}",
                    clip["id"].as_str()?,
                    clip["kind"].as_str()?,
                    clip["name"].as_str()?,
                    clip["start"].as_f64()?,
                    clip["end"].as_f64()?,
                    clip["trackId"].as_str()?
                ))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(Outcome::new(
        human,
        json!({"clips": clips, "count": super::clip_count(&ctx.project)}),
    ))
}

/// Loads the current clip JSON after a successful edit.
fn edited_clip_json(project: &ezdit_model::Project, clip_id: &str) -> Value {
    let id = ClipId::from(clip_id);
    project
        .tracks
        .iter()
        .find_map(|track| {
            track
                .clips
                .iter()
                .find(|clip| clip.id == id)
                .map(|clip| clip_json(track, clip))
        })
        .unwrap_or(Value::Null)
}

fn clip_move(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let start = parse::req_f64(args, "start")?;
    parse::non_negative("start", start)?;
    let mut ctx = Ctx::load(globals)?;
    let (current_track, _) = require_clip(&ctx.project, &args.positionals[0])?;
    let target_id = args
        .get("track")
        .map_or_else(|| current_track.id.clone(), TrackId::from);
    if let Some(track_ref) = args.get("track") {
        require_track(&ctx.project, track_ref)?;
    }
    let before = ctx.arc();
    let clip_id = ClipId::from(args.positionals[0].clone());
    let next = ops::move_clip(&before, &clip_id, &target_id, start);
    if std::sync::Arc::ptr_eq(&before, &next) {
        return Err(error(format!(
            "clip `{}` could not be moved (locked track, kind mismatch, or already there)",
            args.positionals[0]
        )));
    }
    let value = edited_clip_json(&next, &args.positionals[0]);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Moved clip {} to {:.2}s", args.positionals[0], start),
        json!({"clip": value}),
    ))
}

fn clip_trim(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let in_time = parse::opt_f64(args, "in")?;
    let out_time = parse::opt_f64(args, "out")?;
    let duration = parse::opt_f64(args, "duration")?;
    if in_time.is_none() && out_time.is_none() && duration.is_none() {
        return Err(usage(
            "clip trim needs at least one of --in, --out, --duration",
        ));
    }
    let mut ctx = Ctx::load(globals)?;
    let (_, clip) = require_clip(&ctx.project, &args.positionals[0])?;
    let clip_id = ClipId::from(args.positionals[0].clone());
    let mut current = ctx.arc();
    if let Some(in_time) = in_time {
        parse::non_negative("in", in_time)?;
        current = ops::trim_clip(&current, &clip_id, TrimEdge::Start, in_time);
    }
    if let Some(out_time) = out_time {
        parse::non_negative("out", out_time)?;
        let start = current
            .find_clip(&clip_id)
            .map_or(clip.start, |found| found.start);
        if out_time <= start {
            return Err(usage("--out must be after the clip start"));
        }
        current = ops::trim_clip(&current, &clip_id, TrimEdge::End, out_time);
    }
    if let Some(duration) = duration {
        if duration <= 0.0 {
            return Err(usage("--duration must be positive"));
        }
        let start = current
            .find_clip(&clip_id)
            .map_or(clip.start, |found| found.start);
        current = ops::trim_clip(&current, &clip_id, TrimEdge::End, start + duration);
    }
    let value = edited_clip_json(&current, &args.positionals[0]);
    ctx.save_arc(&ctx.arc(), current)?;
    Ok(Outcome::new(
        format!("Trimmed clip {}", args.positionals[0]),
        json!({"clip": value}),
    ))
}

fn clip_split(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let at = parse::req_f64(args, "at")?;
    parse::non_negative("at", at)?;
    let mut ctx = Ctx::load(globals)?;
    require_clip(&ctx.project, &args.positionals[0])?;
    let before = ctx.arc();
    let clip_id = ClipId::from(args.positionals[0].clone());
    let next = ops::split_clip(&before, &clip_id, at);
    if std::sync::Arc::ptr_eq(&before, &next) {
        return Err(error(format!(
            "clip `{}` cannot be split at {at:.2}s (too close to an edge)",
            args.positionals[0]
        )));
    }
    let mut halves: Vec<Value> = Vec::new();
    for track in &next.tracks {
        for clip in &track.clips {
            if clip.start >= at - 0.001 && (clip.id == clip_id || (clip.start - at).abs() < 0.001) {
                halves.push(clip_json(track, clip));
            }
        }
    }
    if halves.is_empty() {
        for track in &next.tracks {
            for clip in &track.clips {
                halves.push(clip_json(track, clip));
            }
        }
    }
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Split clip {} at {:.2}s", args.positionals[0], at),
        json!({"clips": halves}),
    ))
}

fn clip_delete(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let mut ctx = Ctx::load(globals)?;
    require_clip(&ctx.project, &args.positionals[0])?;
    let before = ctx.arc();
    let clip_id = ClipId::from(args.positionals[0].clone());
    let next = ops::remove_clip(&before, &clip_id);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Deleted clip {}", args.positionals[0]),
        json!({"id": args.positionals[0], "deleted": true}),
    ))
}

fn frame_kind(raw: &str) -> Result<Option<DeviceFrameKind>, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "none" => Ok(None),
        "browser" => Ok(Some(DeviceFrameKind::Browser)),
        "window" | "macos" => Ok(Some(DeviceFrameKind::Macos)),
        "laptop" => Ok(Some(DeviceFrameKind::Laptop)),
        "phone" => Ok(Some(DeviceFrameKind::Phone)),
        other => Err(usage(format!(
            "--frame must be none, browser, window, macos, laptop or phone, got `{other}`"
        ))),
    }
}

fn mask_shape(raw: &str) -> Result<MaskShape, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "rect" | "rectangle" => Ok(MaskShape::Rectangle),
        "rounded" => Ok(MaskShape::Rounded),
        "circle" => Ok(MaskShape::Circle),
        "square" => Ok(MaskShape::Square),
        "full" => Ok(MaskShape::Full),
        other => Err(usage(format!(
            "--webcam-shape must be rect, rounded, circle, square or full, got `{other}`"
        ))),
    }
}

fn clip_set(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let mut ctx = Ctx::load(globals)?;
    let (track, clip) = require_clip(&ctx.project, &args.positionals[0])?;
    let track_id = track.id.clone();
    let clip_id = ClipId::from(args.positionals[0].clone());
    let current_effects = clip.effects;
    let current_mask = clip.mask.clone();
    let current_frame_color = clip.frame.as_ref().and_then(|frame| frame.color.clone());

    let mut patch = ClipPatch::default();
    if let Some(volume) = parse::opt_f64(args, "volume")? {
        if volume < 0.0 {
            return Err(usage("--volume must be >= 0"));
        }
        patch.volume = Some(volume);
    }
    if let Some(muted) = parse::opt_bool(args, "mute")? {
        patch.muted = Some(muted);
    }
    if let Some(shadow) = parse::opt_f64(args, "shadow")? {
        if !(0.0..=1.0).contains(&shadow) {
            return Err(usage("--shadow must be between 0 and 1"));
        }
        patch.shadow = Some(Some(Shadow {
            opacity: Some(shadow),
            ..Shadow::default()
        }));
    }
    if let Some(raw) = args.get("frame") {
        let kind = frame_kind(raw)?;
        patch.frame = Some(kind.map(|kind| DeviceFrame {
            kind,
            color: current_frame_color.clone(),
        }));
    }
    if let Some(raw) = args.get("webcam-shape") {
        let shape = mask_shape(raw)?;
        let mut mask = current_mask.clone().unwrap_or_default();
        mask.shape = shape;
        patch.mask = Some(Some(mask));
    }
    if let Some(matte) = parse::opt_bool(args, "webcam-matte")? {
        patch.effects = Some(ClipEffects {
            matte: Some(matte),
            ..current_effects
        });
    }

    let before = ctx.arc();
    let mut next = before.clone();

    // Transform fields through the dedicated op (clamped).
    let transform_patch = TransformPatch {
        x: parse::opt_f64(args, "x")?,
        y: parse::opt_f64(args, "y")?,
        width: parse::opt_f64(args, "width")?,
        height: parse::opt_f64(args, "height")?,
        scale: parse::opt_f64(args, "scale")?,
        rotation: parse::opt_f64(args, "rotate")?,
        opacity: parse::opt_f64(args, "opacity")?,
        radius: parse::opt_f64(args, "radius")?,
    };
    let any_transform = transform_patch != TransformPatch::default();
    if any_transform {
        next = ops::set_clip_transform(&next, &clip_id, transform_patch);
    }

    // Fades through the dedicated op (audio vs video semantics live there).
    let fade_in = parse::opt_f64(args, "fade-in")?;
    let fade_out = parse::opt_f64(args, "fade-out")?;
    if fade_in.is_some() || fade_out.is_some() {
        next = ops::set_clip_fades(
            &next,
            &clip_id,
            ezdit_model::ClipFades { fade_in, fade_out },
        );
    }

    if !patch.is_empty() {
        next = ops::update_clip(&next, &clip_id, patch);
    }

    // Speed: the schema has no speed field, so it lives in clip extras and
    // rescales the visible duration against the previously visible source span.
    if let Some(speed) = parse::opt_f64(args, "speed")? {
        if speed <= 0.0 {
            return Err(usage("--speed must be positive"));
        }
        let editing = (*next).clone();
        let mut project = editing;
        for track in &mut project.tracks {
            if track.id != track_id {
                continue;
            }
            for item in &mut track.clips {
                if item.id == clip_id {
                    let old_speed = item
                        .extra
                        .get("speed")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.0)
                        .max(f64::MIN_POSITIVE);
                    item.duration = (item.duration * old_speed / speed).max(0.05);
                    item.extra
                        .insert("speed".to_owned(), serde_json::Value::from(speed));
                }
            }
        }
        next = std::sync::Arc::new(project);
    }

    let value = edited_clip_json(&next, &args.positionals[0]);
    let changed = ctx.save_arc(&before, next)?;
    let _ = changed;
    Ok(Outcome::new(
        format!("Updated clip {}", args.positionals[0]),
        json!({"clip": value}),
    ))
}

fn clip_fill_center(globals: &Globals, args: &Args, fill: bool) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<clip-id>")?;
    let mut ctx = Ctx::load(globals)?;
    let (_, clip) = require_clip(&ctx.project, &args.positionals[0])?;
    if clip.kind == ClipKind::Audio {
        return Err(error(
            "audio clips have no canvas transform to fill or center",
        ));
    }
    let canvas_w = f64::from(ctx.project.canvas.width.max(1));
    let canvas_h = f64::from(ctx.project.canvas.height.max(1));
    let transform = clip.transform;
    let clip_id = ClipId::from(args.positionals[0].clone());
    let patch = if fill {
        let source_w = if transform.width > 0.0 {
            transform.width
        } else {
            canvas_w
        };
        let source_h = if transform.height > 0.0 {
            transform.height
        } else {
            canvas_h
        };
        let scale = (canvas_w / source_w).max(canvas_h / source_h);
        let width = source_w * scale;
        let height = source_h * scale;
        TransformPatch {
            x: Some((canvas_w - width) / 2.0),
            y: Some((canvas_h - height) / 2.0),
            width: Some(width),
            height: Some(height),
            scale: Some(1.0),
            rotation: Some(0.0),
            radius: Some(0.0),
            ..TransformPatch::default()
        }
    } else {
        TransformPatch {
            x: Some((canvas_w - transform.width) / 2.0),
            y: Some((canvas_h - transform.height) / 2.0),
            ..TransformPatch::default()
        }
    };
    let before = ctx.arc();
    let next = ops::set_clip_transform(&before, &clip_id, patch);
    if std::sync::Arc::ptr_eq(&before, &next) {
        return Err(error(format!(
            "clip `{}` is already {}",
            args.positionals[0],
            if fill {
                "filling the canvas"
            } else {
                "centered"
            }
        )));
    }
    let value = edited_clip_json(&next, &args.positionals[0]);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "{} clip {}",
            if fill {
                "Filled canvas with"
            } else {
                "Centered"
            },
            args.positionals[0]
        ),
        json!({"clip": value}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    /// Creates a project with one placed clip and returns (root, app_data, clip_id).
    fn project_with_clip(dir: &tempfile::TempDir) -> (String, String, String) {
        let app_data = dir.path().join("appdata");
        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Timeline Demo",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let root: String = serde_json::from_str::<Value>(&created.stdout).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();
        let source = dir.path().join("take.mp4");
        std::fs::write(&source, b"fake video bytes").unwrap();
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
        let clip_id = serde_json::from_str::<Value>(&imported.stdout).unwrap()["clip"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        (root, app_data.to_string_lossy().into_owned(), clip_id)
    }

    #[test]
    fn track_and_clip_edits_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data, clip_id) = project_with_clip(&dir);

        let added = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "track",
            "add",
            "webcam",
            "--name",
            "Cam",
        ]));
        assert_eq!(added.code, 0, "{}", added.stderr);
        let added_json: Value = serde_json::from_str(&added.stdout).unwrap();
        assert_eq!(added_json["track"]["name"], "Cam");
        let webcam_track = added_json["track"]["id"].as_str().unwrap().to_owned();

        let muted = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "track",
            "set",
            &webcam_track,
            "--mute",
            "true",
        ]));
        assert_eq!(muted.code, 0, "{}", muted.stderr);

        // Clip set: volume, opacity, speed (duration rescales), frame, shadow.
        let set = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "set",
            &clip_id,
            "--volume",
            "0.5",
            "--opacity",
            "0.75",
            "--speed",
            "2",
            "--shadow",
            "0.4",
            "--frame",
            "browser",
        ]));
        assert_eq!(set.code, 0, "{}", set.stderr);
        let set_json: Value = serde_json::from_str(&set.stdout).unwrap();
        assert_eq!(set_json["clip"]["volume"], 0.5);
        assert_eq!(set_json["clip"]["transform"]["opacity"], 0.75);
        assert_eq!(set_json["clip"]["speed"], 2.0);
        assert_eq!(set_json["clip"]["frame"]["type"], "browser");

        let split = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "split",
            &clip_id,
            "--at",
            "2",
        ]));
        assert_eq!(split.code, 0, "{}", split.stderr);

        let list = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "list",
        ]));
        let list_json: Value = serde_json::from_str(&list.stdout).unwrap();
        assert_eq!(list_json["count"], 2);
        let second_id = list_json["clips"][1]["id"].as_str().unwrap().to_owned();

        // Trim the second half by duration, move it, fill + center are idempotent-ish.
        let trimmed = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "trim",
            &second_id,
            "--duration",
            "1",
        ]));
        assert_eq!(trimmed.code, 0, "{}", trimmed.stderr);

        // The placed clip starts centred, so offset it before centering.
        let offset = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "set",
            &second_id,
            "--x",
            "100",
            "--y",
            "100",
        ]));
        assert_eq!(offset.code, 0, "{}", offset.stderr);

        let centered = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "center",
            &second_id,
        ]));
        assert_eq!(centered.code, 0, "{}", centered.stderr);

        let filled = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "fill",
            &second_id,
        ]));
        assert_eq!(filled.code, 0, "{}", filled.stderr);

        let moved = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "move",
            &second_id,
            "--start",
            "20",
        ]));
        assert_eq!(moved.code, 0, "{}", moved.stderr);

        let deleted = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "delete",
            &second_id,
        ]));
        assert_eq!(deleted.code, 0, "{}", deleted.stderr);

        let removed_track = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "track",
            "remove",
            &webcam_track,
        ]));
        assert_eq!(removed_track.code, 0, "{}", removed_track.stderr);
    }

    #[test]
    fn clip_errors_are_classified() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data, _clip) = project_with_clip(&dir);

        let missing = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "set",
            "nope",
            "--volume",
            "0.5",
        ]));
        assert_eq!(missing.code, 1);

        let usage_run = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "clip",
            "move",
            "x",
        ]));
        assert_eq!(usage_run.code, 2);

        let bad_track = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "track",
            "add",
            "bogus",
        ]));
        assert_eq!(bad_track.code, 2);
    }
}
