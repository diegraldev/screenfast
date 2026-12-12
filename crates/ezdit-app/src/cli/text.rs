//! `screenfast captions …` and `screenfast keys …` commands.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ezdit_model::{
    Caption, CaptionFont, CaptionId, CaptionPatch, CaptionPosition, CaptionStyle, ClipKind,
    KeystrokeChip, KeystrokeKind, KeystrokePosition,
};
use serde_json::{Value, json};

use super::parse;
use super::parse::{Args, CliError, usage};
use super::{Ctx, Globals, Outcome, enum_str, error, extra_object, obj_bool, obj_string};

/// Legacy key the CLI stored the caption default under before
/// `ezdit_model::CAPTION_STYLE_KEY` existed; read as a fallback in
/// `caption_style` and migrated on the next write.
const CAPTION_STYLE_KEY: &str = ezdit_model::LEGACY_CAPTION_STYLE_KEY;

// ---------------------------------------------------------------------------
// Captions
// ---------------------------------------------------------------------------

fn caption_json(caption: &Caption) -> Value {
    let mut value = serde_json::to_value(caption).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        let style = crate::inspector::pure::resolve_caption_style(caption);
        map.insert(
            "resolvedStyle".to_owned(),
            serde_json::to_value(&style).unwrap_or(Value::Null),
        );
    }
    value
}

fn spread_words(text: &str, start: f64, end: f64) -> Vec<ezdit_model::CaptionWord> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let span = (end - start).max(0.1);
    let slice = span / tokens.len() as f64;
    tokens
        .iter()
        .enumerate()
        .map(|(index, token)| ezdit_model::CaptionWord {
            text: (*token).to_owned(),
            start: start + slice * index as f64,
            end: start + slice * (index + 1) as f64,
        })
        .collect()
}

fn caption_position(raw: &str) -> Result<CaptionPosition, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "tl" | "top-left" | "topleft" => Ok(CaptionPosition::TopLeft),
        "tc" | "top" | "top-center" | "topcentre" => Ok(CaptionPosition::Top),
        "tr" | "top-right" | "topright" => Ok(CaptionPosition::TopRight),
        "ml" | "middle-left" => Ok(CaptionPosition::MiddleLeft),
        "c" | "center" | "centre" | "middle" => Ok(CaptionPosition::Middle),
        "mr" | "middle-right" => Ok(CaptionPosition::MiddleRight),
        "bl" | "bottom-left" | "bottomleft" => Ok(CaptionPosition::BottomLeft),
        "bc" | "bottom" | "bottom-center" | "bottomcentre" => Ok(CaptionPosition::Bottom),
        "br" | "bottom-right" | "bottomright" => Ok(CaptionPosition::BottomRight),
        other => Err(usage(format!(
            "--position must be tl|tc|tr|ml|c|mr|bl|bc|br, got `{other}`"
        ))),
    }
}

fn keystroke_position(raw: &str) -> Result<KeystrokePosition, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "tl" | "top-left" | "topleft" => Ok(KeystrokePosition::TopLeft),
        "tc" | "top-center" | "topcentre" => Ok(KeystrokePosition::TopCenter),
        "tr" | "top-right" | "topright" => Ok(KeystrokePosition::TopRight),
        "ml" | "middle-left" => Ok(KeystrokePosition::MiddleLeft),
        "c" | "center" | "centre" | "middle-center" => Ok(KeystrokePosition::MiddleCenter),
        "mr" | "middle-right" => Ok(KeystrokePosition::MiddleRight),
        "bl" | "bottom-left" | "bottomleft" => Ok(KeystrokePosition::BottomLeft),
        "bc" | "bottom-center" | "bottomcentre" => Ok(KeystrokePosition::BottomCenter),
        "br" | "bottom-right" | "bottomright" => Ok(KeystrokePosition::BottomRight),
        other => Err(usage(format!(
            "--position must be tl|tc|tr|ml|c|mr|bl|bc|br, got `{other}`"
        ))),
    }
}

fn caption_font(raw: &str) -> Result<CaptionFont, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "sans" => Ok(CaptionFont::Sans),
        "serif" => Ok(CaptionFont::Serif),
        "mono" | "monospace" => Ok(CaptionFont::Mono),
        other => Err(usage(format!(
            "--font must be sans, serif or mono, got `{other}`"
        ))),
    }
}

/// Dispatches the `captions` subcommand.
pub(crate) fn run_captions(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`captions` needs a subcommand: list, add, update, remove, generate, style, export-srt, export-vtt",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => {
            let ctx = Ctx::load(globals)?;
            let captions: Vec<Value> = ctx.project.captions.iter().map(caption_json).collect();
            let human = if captions.is_empty() {
                "No captions yet. Run `screenfast captions add …` or `captions generate`."
                    .to_owned()
            } else {
                captions
                    .iter()
                    .filter_map(|caption| {
                        Some(format!(
                            "{}  {:.2}s..{:.2}s  {}",
                            caption["id"].as_str()?,
                            caption["start"].as_f64()?,
                            caption["end"].as_f64()?,
                            caption["text"].as_str()?
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::new(
                human,
                json!({"captions": captions, "count": ctx.project.captions.len()}),
            ))
        }
        "add" => caption_add(globals, &args),
        "update" => caption_update(globals, &args),
        "remove" => caption_remove(globals, &args),
        "generate" => caption_generate(globals, &args),
        "style" => caption_style(globals, &args),
        "export-srt" => caption_export(globals, &args, false),
        "export-vtt" => caption_export(globals, &args, true),
        other => Err(usage(format!(
            "unknown captions subcommand `{other}`; expected list, add, update, remove, generate, style, export-srt, export-vtt"
        ))),
    }
}

fn caption_add(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let start = parse::non_negative("start", parse::req_f64(args, "start")?)?;
    let end = parse::req_f64(args, "end")?;
    if end <= start {
        return Err(usage("--end must be after --start"));
    }
    let text = args
        .get("text")
        .ok_or_else(|| usage("--text is required; run `screenfast --help` for usage"))?
        .to_owned();
    if text.trim().is_empty() {
        return Err(usage("--text must not be empty"));
    }
    let mut ctx = Ctx::load(globals)?;
    let caption = Caption {
        id: CaptionId::from(ezdit_model::fresh_id()),
        start,
        end,
        text: text.clone(),
        words: spread_words(&text, start, end),
        // New captions inherit the project-wide default style, if one was
        // picked globally (`captions style` with no captions yet).
        style: ctx.project.caption_style(),
        extra: Default::default(),
    };
    let mut captions = ctx.project.captions.clone();
    captions.push(caption.clone());
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_captions(&before, captions);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Added caption {} ({:.2}s..{:.2}s)",
            caption.id.as_str(),
            start,
            end
        ),
        json!({"caption": caption_json(&caption)}),
    ))
}

fn caption_update(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<cue-id>")?;
    let id = CaptionId::from(args.positionals[0].clone());
    let mut ctx = Ctx::load(globals)?;
    let Some(existing) = ctx.project.captions.iter().find(|c| c.id == id).cloned() else {
        return Err(error(format!(
            "no caption `{}` exists; run `screenfast captions list`",
            args.positionals[0]
        )));
    };
    let start = parse::opt_f64(args, "start")?.unwrap_or(existing.start);
    let end = parse::opt_f64(args, "end")?.unwrap_or(existing.end);
    parse::non_negative("start", start)?;
    if end <= start {
        return Err(usage("--end must be after --start"));
    }
    let mut patch = CaptionPatch {
        start: Some(start),
        end: Some(end),
        ..CaptionPatch::default()
    };
    if let Some(text) = args.get("text") {
        if text.trim().is_empty() {
            return Err(usage("--text must not be empty"));
        }
        let retexted = crate::inspector::pure::retext_caption(&existing, text);
        patch.text = Some(retexted.text);
        patch.words = Some(retexted.words);
    } else if start != existing.start || end != existing.end {
        let retimed = crate::inspector::pure::retime_caption(&existing, start, end);
        patch.start = Some(retimed.start);
        patch.end = Some(retimed.end);
        patch.words = Some(retimed.words);
    }
    let before = ctx.arc();
    let next = ezdit_model::ops::update_caption(&before, &id, patch);
    let updated = next
        .captions
        .iter()
        .find(|c| c.id == id)
        .map(caption_json)
        .unwrap_or(Value::Null);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Updated caption {}", args.positionals[0]),
        json!({"caption": updated}),
    ))
}

fn caption_remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<cue-id>")?;
    let id = args.positionals[0].clone();
    let mut ctx = Ctx::load(globals)?;
    if !ctx.project.captions.iter().any(|c| c.id.as_str() == id) {
        return Err(error(format!(
            "no caption `{id}` exists; run `screenfast captions list`"
        )));
    }
    let mut captions = ctx.project.captions.clone();
    captions.retain(|c| c.id.as_str() != id);
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_captions(&before, captions);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Removed caption {id}"),
        json!({"id": id, "removed": true}),
    ))
}

fn caption_style(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;

    // Current effective style: the project-wide default, else the legacy CLI
    // stored default, else the first caption's resolved style, else the
    // panel defaults.
    let mut style = ctx.project.caption_style().unwrap_or_else(|| {
        let mut style = ctx.project.captions.first().map_or_else(
            CaptionStyle::default,
            crate::inspector::pure::resolve_caption_style,
        );
        if let Some(map) = extra_object(&ctx.project, CAPTION_STYLE_KEY) {
            if let Some(font) = obj_string(&map, "font") {
                style.font = caption_font(&font).unwrap_or(style.font);
            }
            if let Some(size) = map.get("size").and_then(Value::as_f64) {
                style.size = size;
            }
            if let Some(position) = obj_string(&map, "position") {
                style.position = caption_position(&position).unwrap_or(style.position);
            }
            if let Some(margin) = map.get("margin").and_then(Value::as_f64) {
                style.margin = Some(margin);
            }
            style.highlight_word = obj_bool(&map, "highlightWord").unwrap_or(style.highlight_word);
        }
        style
    });

    let mut changed = false;
    if let Some(raw) = args.get("font") {
        style.font = caption_font(raw)?;
        changed = true;
    }
    if let Some(size) = parse::opt_f64(args, "size")? {
        if size <= 0.0 {
            return Err(usage("--size must be positive"));
        }
        style.size = size;
        changed = true;
    }
    let position = match args.get("position") {
        Some(raw) => {
            changed = true;
            let parsed = caption_position(raw)?;
            style.position = parsed;
            Some(parsed)
        }
        None => None,
    };
    if let Some(highlight) = parse::opt_bool(args, "highlight-word")? {
        style.highlight_word = highlight;
        changed = true;
    }
    let margin = parse::opt_f64(args, "margin")?;
    if let Some(margin) = margin {
        if !(0.0..=ezdit_model::MAX_EDGE_MARGIN).contains(&margin) {
            return Err(usage("--margin must be between 0 and 200"));
        }
        style.margin = Some(margin);
        changed = true;
    }

    if changed {
        let mut project = ctx.project.clone();
        // Whatever was picked becomes the project-wide default, so captions
        // added later inherit it (this also migrates the legacy CLI key).
        project.set_caption_style(Some(style.clone()));
        if !project.captions.is_empty() {
            // Position applies globally and clears drag overrides (GUI semantics);
            // typography/margin apply to every caption too, each keeping its
            // own anchor unless --position was given.
            if let Some(position) = position {
                let arc = Arc::new(project.clone());
                project = (*ezdit_model::ops::set_all_caption_positions(&arc, position)).clone();
            }
            for caption in &mut project.captions {
                let mut next_style = crate::inspector::pure::resolve_caption_style(caption);
                next_style.font = style.font;
                next_style.size = style.size;
                next_style.highlight_word = style.highlight_word;
                if let Some(margin) = margin {
                    next_style.margin = Some(margin);
                }
                if position.is_none() {
                    // Typography-only change keeps each caption's own position.
                    next_style.position =
                        crate::inspector::pure::resolve_caption_style(caption).position;
                } else if let Some(pos) = position {
                    next_style.position = pos;
                }
                caption.style = Some(next_style);
            }
            // set_all_caption_positions above re-seeds the default from the
            // first caption; restore the full picked style (with margin).
            project.set_caption_style(Some(style.clone()));
        }
        project.updated_at = ezdit_model::now_iso8601();
        ctx.save(project)?;
    }

    Ok(Outcome::new(
        format!(
            "captions style: font={} size={} position={} highlightWord={} margin={}",
            enum_str(&style.font),
            style.size,
            enum_str(&style.position),
            style.highlight_word,
            style.margin_value()
        ),
        json!({"style": serde_json::to_value(&style).unwrap_or(Value::Null)}),
    ))
}

fn caption_generate(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let language = args.get("language").map(ToOwned::to_owned);
    let mut ctx = Ctx::load(globals)?;
    let client = ezdit_ml::HexClient::detect()
        .map_err(|e| error(format!("Hex transcription is unavailable: {e}")))?;
    let engine = Arc::new(ezdit_media::MediaEngine::new(
        ezdit_media::MediaEngineOptions::default(),
    ));
    register_project_assets(&engine, &ctx);
    let audio = crate::engines::EngineAudioSource::new(engine);
    let options = crate::flows::captions::CaptionOptions {
        language,
        layout: Default::default(),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let generated =
        crate::flows::captions::generate(&ctx.project, &audio, &client, &options, &cancel, |_| {})
            .map_err(|e| error(format!("{e}")))?;
    let captions = generated.captions.clone();
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_captions(&before, captions.clone());
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Generated {} caption(s) with {} word(s)",
            captions.len(),
            generated.words()
        ),
        json!({
            "captions": captions.iter().map(caption_json).collect::<Vec<_>>(),
            "count": captions.len(),
            "words": generated.words(),
            "language": generated.transcript.language,
            "model": generated.transcript.model,
        }),
    ))
}

/// Registers every persisted project asset with a fresh media engine.
pub(crate) fn register_project_assets(engine: &ezdit_media::MediaEngine, ctx: &Ctx) {
    let bundle_root = ctx.root.clone();
    for asset in ctx.project.assets.clone().unwrap_or_default() {
        let path = asset
            .rel_path
            .as_deref()
            .map(|rel| bundle_root.join(rel))
            .filter(|path| path.is_file())
            .or_else(|| asset.abs_path.as_deref().map(PathBuf::from))
            .filter(|path| path.is_file());
        if let Some(path) = path {
            let _ = engine.register(asset.id.clone(), &path, asset.metadata.clone());
        }
    }
    if let Ok(count) = crate::engines::ensure_bundled_sfx_registered(engine, &ctx.app_data) {
        let _ = count;
    }
    if let Ok(count) = crate::engines::ensure_bundled_backgrounds_registered(engine, &ctx.app_data)
    {
        let _ = count;
    }
}

fn caption_export(globals: &Globals, args: &Args, vtt: bool) -> Result<Outcome, CliError> {
    args.require_positionals(1, if vtt { "<output.vtt>" } else { "<output.srt>" })?;
    let output = PathBuf::from(&args.positionals[0]);
    let ctx = Ctx::load(globals)?;
    let range_end = ctx
        .project
        .captions
        .iter()
        .map(|caption| caption.end)
        .fold(ctx.project.duration(), f64::max);
    let cues = ezdit_export::project_captions(&ctx.project.captions, 0.0, range_end);
    let content = if vtt {
        ezdit_export::to_vtt(&cues)
    } else {
        ezdit_export::to_srt(&cues)
    };
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| error(format!("could not create {}: {e}", parent.display())))?;
    }
    std::fs::write(&output, &content)
        .map_err(|e| error(format!("could not write {}: {e}", output.display())))?;
    Ok(Outcome::new(
        format!("Wrote {} caption(s) to {}", cues.len(), output.display()),
        json!({"path": output.to_string_lossy(), "cues": cues.len()}),
    ))
}

// ---------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------

fn keystroke_json(chip: &KeystrokeChip) -> Value {
    let mut value = serde_json::to_value(chip).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.insert("kind".to_owned(), json!(enum_str(&chip.kind)));
    }
    value
}

/// Dispatches the `keys` subcommand.
pub(crate) fn run_keys(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`keys` needs a subcommand: list, add, remove, generate, style",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => {
            let ctx = Ctx::load(globals)?;
            let chips = ctx
                .project
                .keystrokes
                .clone()
                .unwrap_or_default()
                .iter()
                .map(keystroke_json)
                .collect::<Vec<_>>();
            let human = if chips.is_empty() {
                "No keystroke chips yet. Run `keys add …` or `keys generate`.".to_owned()
            } else {
                chips
                    .iter()
                    .filter_map(|chip| {
                        Some(format!(
                            "{}  {:.2}s..{:.2}s  {}",
                            chip["id"].as_str()?,
                            chip["start"].as_f64()?,
                            chip["end"].as_f64()?,
                            chip["text"].as_str()?
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::new(
                human,
                json!({"keystrokes": chips, "count": ctx.project.keystrokes.as_deref().unwrap_or_default().len()}),
            ))
        }
        "add" => key_add(globals, &args),
        "remove" => key_remove(globals, &args),
        "generate" => key_generate(globals),
        "style" => key_style(globals, &args),
        other => Err(usage(format!(
            "unknown keys subcommand `{other}`; expected list, add, remove, generate, style"
        ))),
    }
}

fn key_add(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let start = parse::non_negative("start", parse::req_f64(args, "start")?)?;
    let end = parse::req_f64(args, "end")?;
    if end <= start {
        return Err(usage("--end must be after --start"));
    }
    let label = args
        .get("label")
        .ok_or_else(|| usage("--label is required; run `screenfast --help` for usage"))?
        .to_owned();
    if label.trim().is_empty() {
        return Err(usage("--label must not be empty"));
    }
    let mut chip = crate::inspector::pure::create_keystroke(start);
    chip.start = start;
    chip.end = end;
    chip = crate::inspector::pure::retext_keystroke(&chip, &label);
    chip.kind = if label.contains('+') {
        KeystrokeKind::Shortcut
    } else if label.split_whitespace().count() > 1 {
        KeystrokeKind::Typing
    } else {
        KeystrokeKind::Key
    };
    let mut ctx = Ctx::load(globals)?;
    let mut chips = ctx.project.keystrokes.clone().unwrap_or_default();
    chips.push(chip.clone());
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_keystrokes(&before, chips);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Added keystroke {} `{label}`", chip.id.as_str()),
        json!({"keystroke": keystroke_json(&chip)}),
    ))
}

fn key_remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<key-id>")?;
    let id = args.positionals[0].clone();
    let mut ctx = Ctx::load(globals)?;
    if !ctx
        .project
        .keystrokes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|chip| chip.id.as_str() == id)
    {
        return Err(error(format!(
            "no keystroke `{id}` exists; run `screenfast keys list`"
        )));
    }
    let mut chips = ctx.project.keystrokes.clone().unwrap_or_default();
    chips.retain(|chip| chip.id.as_str() != id);
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_keystrokes(&before, chips);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Removed keystroke {id}"),
        json!({"id": id, "removed": true}),
    ))
}

fn key_generate(globals: &Globals) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let paths = ctx.paths();
    let mut added = 0_usize;
    let mut clips_done = 0_usize;
    let mut warnings: Vec<String> = Vec::new();
    let screen_clips: Vec<ezdit_core::ClipId> = ctx
        .project
        .clips()
        .filter(|clip| clip.kind == ClipKind::Screen)
        .map(|clip| clip.id.clone())
        .collect();
    if screen_clips.is_empty() {
        return Err(error(
            "no screen clip exists to generate keystrokes from; import a screen recording with telemetry first",
        ));
    }
    for clip_id in &screen_clips {
        let Some(telemetry) = ezdit_storage::telemetry_for_clip(&ctx.project, clip_id, &paths)
        else {
            warnings.push(format!(
                "clip {} has no telemetry sidecar",
                clip_id.as_str()
            ));
            continue;
        };
        let options = crate::flows::recording::AutoEditOptions {
            auto_zoom: false,
            keystrokes: true,
            sfx: false,
            ..Default::default()
        };
        let result = crate::flows::recording::regenerate_auto_edit(
            &ctx.project,
            clip_id,
            &telemetry,
            &options,
        );
        added += result.keystrokes_added;
        clips_done += 1;
        if let Some(warning) = result.warning {
            warnings.push(warning);
        }
        ctx.project = result.project;
    }
    if clips_done == 0 {
        return Err(error(
            "no telemetry was found for any screen clip; record with ScreenFast or place a telemetry sidecar in the bundle first",
        ));
    }
    ctx.project.updated_at = ezdit_model::now_iso8601();
    let saved = ctx.project.clone();
    ctx.save(saved)?;
    let chips = ctx
        .project
        .keystrokes
        .clone()
        .unwrap_or_default()
        .iter()
        .map(keystroke_json)
        .collect::<Vec<_>>();
    Ok(Outcome::new(
        format!("Generated {added} keystroke chip(s)"),
        json!({"added": added, "keystrokes": chips, "warnings": warnings}),
    ))
}

fn key_style(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut style = ctx
        .project
        .keystroke_style
        .clone()
        .unwrap_or_else(crate::inspector::pure::default_keystroke_style);
    let mut changed = false;
    let mut patch = ezdit_model::KeystrokeStylePatch::default();
    if let Some(enabled) = parse::opt_bool(args, "enabled")? {
        patch.enabled = Some(enabled);
        style.enabled = enabled;
        changed = true;
    }
    if let Some(size) = parse::opt_f64(args, "size")? {
        if size <= 0.0 {
            return Err(usage("--size must be positive"));
        }
        patch.size = Some(size);
        style.size = size;
        changed = true;
    }
    if let Some(opacity) = parse::opt_f64(args, "opacity")? {
        if !(0.0..=1.0).contains(&opacity) {
            return Err(usage("--opacity must be between 0 and 1"));
        }
        patch.opacity = Some(opacity);
        style.opacity = opacity;
        changed = true;
    }
    if let Some(margin) = parse::opt_f64(args, "margin")? {
        if !(0.0..=ezdit_model::MAX_EDGE_MARGIN).contains(&margin) {
            return Err(usage("--margin must be between 0 and 200"));
        }
        patch.margin = Some(margin);
        style.margin = Some(margin);
        changed = true;
    }
    let position = match args.get("position") {
        Some(raw) => {
            changed = true;
            Some(keystroke_position(raw)?)
        }
        None => None,
    };
    if changed || position.is_some() {
        let before = ctx.arc();
        let mut next = if patch != ezdit_model::KeystrokeStylePatch::default() {
            ezdit_model::ops::update_keystroke_style(&before, patch)
        } else {
            before.clone()
        };
        if let Some(position) = position {
            next = ezdit_model::ops::set_all_keystroke_positions(&next, position);
            style.position = position;
        }
        ctx.save_arc(&before, next)?;
    }
    Ok(Outcome::new(
        format!(
            "keys style: enabled={} position={} size={} opacity={} margin={}",
            style.enabled,
            enum_str(&style.position),
            style.size,
            style.opacity,
            style.margin_value()
        ),
        json!({"style": serde_json::to_value(&style).unwrap_or(Value::Null)}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn setup(dir: &tempfile::TempDir) -> (String, String) {
        let app_data = dir.path().join("appdata");
        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Text Demo",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let root = serde_json::from_str::<Value>(&created.stdout).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();
        (root, app_data.to_string_lossy().into_owned())
    }

    #[test]
    fn captions_and_keys_round_trip_with_srt_and_vtt() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data) = setup(&dir);

        let added = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "add",
            "--start",
            "1",
            "--end",
            "3",
            "--text",
            "Hello brave world",
        ]));
        assert_eq!(added.code, 0, "{}", added.stderr);
        let added_json: Value = serde_json::from_str(&added.stdout).unwrap();
        let cue_id = added_json["caption"]["id"].as_str().unwrap().to_owned();
        assert_eq!(added_json["caption"]["words"].as_array().unwrap().len(), 3);

        let updated = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "update",
            &cue_id,
            "--text",
            "Hello again",
            "--end",
            "4",
        ]));
        assert_eq!(updated.code, 0, "{}", updated.stderr);

        let styled = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "style",
            "--font",
            "mono",
            "--size",
            "36",
            "--position",
            "tl",
            "--highlight-word",
            "false",
        ]));
        assert_eq!(styled.code, 0, "{}", styled.stderr);
        let styled_json: Value = serde_json::from_str(&styled.stdout).unwrap();
        assert_eq!(styled_json["style"]["font"], "mono");
        assert_eq!(styled_json["style"]["position"], "topLeft");

        let srt_path = dir.path().join("out.srt");
        let srt = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "export-srt",
            srt_path.to_str().unwrap(),
        ]));
        assert_eq!(srt.code, 0, "{}", srt.stderr);
        let srt_text = std::fs::read_to_string(&srt_path).unwrap();
        assert!(srt_text.contains("Hello again"), "{srt_text}");
        assert!(srt_text.contains("-->"), "{srt_text}");

        let vtt_path = dir.path().join("out.vtt");
        let vtt = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "export-vtt",
            vtt_path.to_str().unwrap(),
        ]));
        assert_eq!(vtt.code, 0, "{}", vtt.stderr);
        assert!(
            std::fs::read_to_string(&vtt_path)
                .unwrap()
                .starts_with("WEBVTT")
        );

        let key = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "keys",
            "add",
            "--start",
            "2",
            "--end",
            "3",
            "--label",
            "Ctrl+Shift+P",
        ]));
        assert_eq!(key.code, 0, "{}", key.stderr);
        let key_json: Value = serde_json::from_str(&key.stdout).unwrap();
        let key_id = key_json["keystroke"]["id"].as_str().unwrap().to_owned();
        assert_eq!(key_json["keystroke"]["kind"], "shortcut");

        let key_style = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "keys",
            "style",
            "--position",
            "br",
            "--size",
            "28",
            "--opacity",
            "0.8",
        ]));
        assert_eq!(key_style.code, 0, "{}", key_style.stderr);

        let removed = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "keys",
            "remove",
            &key_id,
        ]));
        assert_eq!(removed.code, 0, "{}", removed.stderr);

        let removed_caption = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "captions",
            "remove",
            &cue_id,
        ]));
        assert_eq!(removed_caption.code, 0, "{}", removed_caption.stderr);

        // Generate without Hex/screen telemetry fails cleanly (Hex is absent in CI).
        let generated = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "keys",
            "generate",
        ]));
        assert_eq!(generated.code, 1);
    }
}
