//! `canvas`, `zoom`, `blur`, `cursor`, and `audio` commands.

use ezdit_core::{AssetId, BlurBlockId};
use ezdit_model::{
    BackgroundType, BlurBlock, ClipKind, CursorStyle, GradientPreset, Project, ZoomEffect,
    ZoomFocusMode, ZoomSegment,
};
use serde_json::{Value, json};

use super::media;
use super::parse;
use super::parse::{Args, CliError, usage};
use super::{
    Ctx, Globals, Outcome, enum_str, error, extra_object, obj_bool, obj_f64, obj_string,
    put_extra_object,
};

const CURSOR_KEY: &str = "cliCursor";
const AUDIO_KEY: &str = "cliAudio";
const ZOOM_KEY: &str = "cliZoomSettings";

// ---------------------------------------------------------------------------
// Canvas
// ---------------------------------------------------------------------------

/// Dispatches the `canvas` subcommand.
pub(crate) fn run_canvas(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`canvas` needs a subcommand: get, set, background, presets",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "get" => {
            let ctx = Ctx::load(globals)?;
            Ok(Outcome::new(
                canvas_human(&ctx.project),
                canvas_json(&ctx.project),
            ))
        }
        "set" => canvas_set(globals, &args),
        "background" => canvas_background(globals, &args),
        "presets" => Ok(Outcome::new(presets_human(), presets_json())),
        other => Err(usage(format!(
            "unknown canvas subcommand `{other}`; expected get, set, background, presets"
        ))),
    }
}

fn canvas_human(project: &Project) -> String {
    format!(
        "{}x{} @ {:.0}fps",
        project.canvas.width, project.canvas.height, project.canvas.fps
    )
}

fn canvas_json(project: &Project) -> Value {
    json!({
        "width": project.canvas.width,
        "height": project.canvas.height,
        "fps": project.canvas.fps,
        "aspect": aspect_label(project.canvas.width, project.canvas.height),
        "background": background_json(project),
    })
}

#[must_use]
fn aspect_label(width: u32, height: u32) -> String {
    if width == 0 || height == 0 {
        return "0:0".to_owned();
    }
    let divisor = gcd(width, height);
    format!("{}:{}", width / divisor, height / divisor)
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a.max(1)
}

fn canvas_set(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut project = ctx.project.clone();
    if let Some(raw) = args.get("aspect") {
        let (width, height) = aspect_preset(raw)?;
        project.canvas.width = width;
        project.canvas.height = height;
    }
    if let Some(width) = parse::opt_u32(args, "width")? {
        if width == 0 {
            return Err(usage("--width must be positive"));
        }
        project.canvas.width = width;
    }
    if let Some(height) = parse::opt_u32(args, "height")? {
        if height == 0 {
            return Err(usage("--height must be positive"));
        }
        project.canvas.height = height;
    }
    if let Some(fps) = parse::opt_f64(args, "fps")? {
        if fps <= 0.0 {
            return Err(usage("--fps must be positive"));
        }
        project.canvas.fps = fps;
    }
    project.updated_at = ezdit_model::now_iso8601();
    let human = canvas_human(&project);
    ctx.save(project)?;
    Ok(Outcome::new(human, canvas_json(&ctx.project)))
}

fn aspect_preset(raw: &str) -> Result<(u32, u32), CliError> {
    match raw.trim() {
        "16:9" => Ok((1920, 1080)),
        "9:16" => Ok((1080, 1920)),
        "1:1" => Ok((1080, 1080)),
        "4:3" => Ok((1440, 1080)),
        other => Err(usage(format!(
            "--aspect must be 16:9, 9:16, 1:1 or 4:3, got `{other}`"
        ))),
    }
}

/// Friendly background kind name (`solid` for the schema's `color`).
#[must_use]
pub(crate) fn background_kind_name(kind: BackgroundType) -> &'static str {
    match kind {
        BackgroundType::Color => "solid",
        BackgroundType::Gradient => "gradient",
        BackgroundType::Image => "image",
        BackgroundType::Video => "video",
    }
}

fn background_json(project: &Project) -> Value {
    let bg = &project.background;
    json!({
        "kind": background_kind_name(bg.kind),
        "type": enum_str(&bg.kind),
        "from": bg.from,
        "to": bg.to,
        "angle": bg.angle,
        "url": bg.url,
        "blur": bg.blur,
        "gradient": bg.gradient.map(|g| enum_str(&g)),
        "preset": bg.preset.map(|p| enum_str(&p)),
        "assetId": bg.asset_id.as_ref().map(|id| id.as_str()),
        "duration": bg.duration,
        "padding": bg.padding,
    })
}

fn slugify(value: &str) -> String {
    value
        .to_ascii_lowercase()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

fn animated_preset(raw: &str) -> Option<GradientPreset> {
    match raw.to_ascii_lowercase().as_str() {
        "aurora" => Some(GradientPreset::Aurora),
        "mesh" => Some(GradientPreset::Mesh),
        "waves" | "wave" => Some(GradientPreset::Waves),
        "plasma" => Some(GradientPreset::Plasma),
        "sunset" => Some(GradientPreset::Sunset),
        "silk" => Some(GradientPreset::Silk),
        _ => None,
    }
}

fn canvas_background(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut project = ctx.project.clone();
    let mut imported_asset: Option<ezdit_model::ProjectAsset> = None;

    // Resolve --asset first: an existing project asset, a bundled preset id,
    // or a file path that gets imported into the bundle.
    let mut asset_kind: Option<BackgroundType> = None;
    if let Some(raw) = args.get("asset") {
        let raw_path = std::path::Path::new(raw);
        if raw_path.is_file() {
            let asset_id = AssetId::from(ezdit_model::fresh_id());
            let mut registry = ezdit_storage::FileRegistry::from_project(ctx.paths(), &project);
            let mut record = registry
                .register_asset(asset_id.clone(), raw_path, true)
                .map_err(|e| error(format!("{e}")))?;
            if let Ok(probed) = media::probed_asset_record(raw_path, asset_id.clone()) {
                record.metadata = probed.metadata;
            }
            asset_kind = Some(match record.metadata.kind {
                ezdit_model::MediaKind::Image => BackgroundType::Image,
                _ => BackgroundType::Video,
            });
            project.background.duration =
                (record.metadata.duration > 0.0).then_some(record.metadata.duration);
            imported_asset = Some(record);
        } else if let Some(preset) = crate::engines::bundled_background(&AssetId::from(raw)) {
            project.background.asset_id = Some(AssetId::from(preset.asset_id));
            asset_kind = Some(match preset.kind {
                ezdit_model::MediaKind::Image => BackgroundType::Image,
                _ => BackgroundType::Video,
            });
            project.background.duration = (preset.duration > 0.0).then_some(preset.duration);
            project.background.url = None;
        } else if let Some(asset) = project
            .assets
            .clone()
            .unwrap_or_default()
            .iter()
            .find(|entry| entry.id.as_str() == raw || entry.name == raw)
            .cloned()
        {
            project.background.asset_id = Some(asset.id.clone());
            asset_kind = Some(match asset.metadata.kind {
                ezdit_model::MediaKind::Image => BackgroundType::Image,
                _ => BackgroundType::Video,
            });
            project.background.duration =
                (asset.metadata.duration > 0.0).then_some(asset.metadata.duration);
        } else {
            return Err(error(format!(
                "no background asset `{raw}` was found; pass a project asset id, a built-in preset id, or a file path"
            )));
        }
    }

    if let Some(kind_raw) = args.get("kind") {
        project.background.kind = match kind_raw.to_ascii_lowercase().as_str() {
            "solid" | "color" => BackgroundType::Color,
            "gradient" => BackgroundType::Gradient,
            "animated" => BackgroundType::Gradient,
            "image" => BackgroundType::Image,
            "video" => BackgroundType::Video,
            other => {
                return Err(usage(format!(
                    "--kind must be solid, gradient, animated, image or video, got `{other}`"
                )));
            }
        };
        if kind_raw.eq_ignore_ascii_case("animated") && project.background.preset.is_none() {
            project.background.preset = Some(GradientPreset::Aurora);
        }
    } else if let Some(kind) = asset_kind {
        project.background.kind = kind;
    }

    if let Some(preset_raw) = args.get("preset") {
        apply_background_preset(&mut project, preset_raw)?;
    }
    if let Some(color) = args.get("color") {
        project.background.from = color.to_owned();
        if project.background.kind == BackgroundType::Color {
            project.background.to = color.to_owned();
        }
    }
    if let Some(from) = args.get("from") {
        project.background.from = from.to_owned();
    }
    if let Some(to) = args.get("to") {
        project.background.to = to.to_owned();
    }
    if let Some(padding) = parse::opt_f64(args, "padding")? {
        if padding < 0.0 {
            return Err(usage("--padding must be >= 0"));
        }
        project.background.padding = Some(padding);
    }
    if let Some(blur) = parse::opt_f64(args, "blur")? {
        if blur < 0.0 {
            return Err(usage("--blur must be >= 0"));
        }
        project.background.blur = blur;
    }

    if let Some(record) = imported_asset {
        let list = project.assets.get_or_insert_with(Vec::new);
        list.retain(|entry| entry.id != record.id);
        list.push(record);
    }
    project.updated_at = ezdit_model::now_iso8601();
    let value = background_json(&project);
    let human = format!(
        "Background: {} {} → {}",
        value["kind"].as_str().unwrap_or("?"),
        project.background.from,
        project.background.to
    );
    ctx.save(project)?;
    Ok(Outcome::new(
        human,
        json!({
            "background": background_json(&ctx.project),
            "projectId": ctx.project.id.as_str(),
        }),
    ))
}

fn apply_background_preset(project: &mut Project, raw: &str) -> Result<(), CliError> {
    let wanted = slugify(raw);
    // Bundled image/video presets by id, name or file stem.
    for preset in crate::engines::BUNDLED_BACKGROUND_IMAGES
        .iter()
        .chain(crate::engines::BUNDLED_BACKGROUND_VIDEOS.iter())
    {
        if preset.asset_id == raw
            || slugify(preset.name) == wanted
            || slugify(
                preset
                    .file_name
                    .trim_end_matches(".webp")
                    .trim_end_matches(".mp4"),
            ) == wanted
        {
            project.background.kind = match preset.kind {
                ezdit_model::MediaKind::Image => BackgroundType::Image,
                _ => BackgroundType::Video,
            };
            project.background.asset_id = Some(AssetId::from(preset.asset_id));
            project.background.url = None;
            project.background.duration = (preset.duration > 0.0).then_some(preset.duration);
            return Ok(());
        }
    }
    // Gradient swatch presets from the inspector palette.
    for preset in crate::inspector::pure::BACKGROUND_PRESETS {
        if slugify(preset.name) == wanted {
            project.background.kind = BackgroundType::Gradient;
            project.background.from = preset.from.to_owned();
            project.background.to = preset.to.to_owned();
            project.background.angle = preset.angle;
            project.background.preset = preset.motion;
            return Ok(());
        }
    }
    // Animated shader presets.
    if let Some(motion) = animated_preset(raw) {
        project.background.kind = BackgroundType::Gradient;
        project.background.preset = Some(motion);
        return Ok(());
    }
    Err(usage(format!(
        "unknown background preset `{raw}`; run `screenfast canvas presets` for the list"
    )))
}

fn presets_json() -> Value {
    let gradient: Vec<Value> = crate::inspector::pure::BACKGROUND_PRESETS
        .iter()
        .map(|preset| {
            json!({
                "name": preset.name,
                "slug": slugify(preset.name),
                "from": preset.from,
                "to": preset.to,
                "angle": preset.angle,
                "motion": preset.motion.map(|m| enum_str(&m)),
            })
        })
        .collect();
    let animated: Vec<Value> = ["aurora", "mesh", "waves", "plasma", "sunset", "silk"]
        .iter()
        .map(|name| json!({"name": name}))
        .collect();
    let bundled = |presets: &[crate::engines::BundledBackground]| -> Vec<Value> {
        presets
            .iter()
            .map(|preset| {
                json!({
                    "id": preset.asset_id,
                    "name": preset.name,
                    "slug": slugify(preset.name),
                    "fileName": preset.file_name,
                    "kind": enum_str(&preset.kind),
                    "duration": preset.duration,
                    "width": preset.width,
                    "height": preset.height,
                    "from": preset.from,
                    "to": preset.to,
                })
            })
            .collect()
    };
    json!({
        "gradient": gradient,
        "animated": animated,
        "image": bundled(crate::engines::BUNDLED_BACKGROUND_IMAGES),
        "video": bundled(crate::engines::BUNDLED_BACKGROUND_VIDEOS),
        "solid": [
            {"name": "Graphite", "color": "#151513"},
            {"name": "Emerald", "color": "#022c22"},
            {"name": "Aurora", "color": "#083344"},
            {"name": "Cobalt", "color": "#172554"},
            {"name": "Sunset", "color": "#831843"},
            {"name": "Orchid", "color": "#3b0764"},
            {"name": "Bone", "color": "#f2efe9"},
        ],
    })
}

fn presets_human() -> String {
    let mut lines = vec!["Gradient presets:".to_owned()];
    for preset in crate::inspector::pure::BACKGROUND_PRESETS {
        lines.push(format!(
            "  {} ({} → {})",
            preset.name, preset.from, preset.to
        ));
    }
    lines.push("Animated presets: aurora, mesh, waves, plasma, sunset, silk".to_owned());
    lines.push("Built-in images:".to_owned());
    for preset in crate::engines::BUNDLED_BACKGROUND_IMAGES {
        lines.push(format!("  {} ({})", preset.name, preset.asset_id));
    }
    lines.push("Built-in videos:".to_owned());
    for preset in crate::engines::BUNDLED_BACKGROUND_VIDEOS {
        lines.push(format!("  {} ({})", preset.name, preset.asset_id));
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Zoom settings + segments
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct ZoomSettings {
    enabled: bool,
    default_scale: f64,
    spotlight: bool,
    motion_blur: f64,
    effect: ZoomEffect,
}

fn parse_zoom_effect(value: &str) -> Result<ZoomEffect, CliError> {
    serde_json::from_value::<ZoomEffect>(Value::String(value.to_owned())).map_err(|_| {
        usage(format!(
            "unknown zoom effect `{value}`; expected classic, tilt-3d, dynamic-3d, dolly, float or lens"
        ))
    })
}

impl Default for ZoomSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_scale: crate::inspector::pure::ZOOM_DEFAULT_SCALE,
            spotlight: false,
            motion_blur: 0.0,
            effect: ZoomEffect::Classic,
        }
    }
}

fn zoom_settings(project: &Project) -> ZoomSettings {
    let mut settings = ZoomSettings {
        effect: project.zoom_effect(),
        ..ZoomSettings::default()
    };
    if let Some(map) = extra_object(project, ZOOM_KEY) {
        settings.enabled = obj_bool(&map, "enabled").unwrap_or(settings.enabled);
        settings.default_scale = obj_f64(&map, "defaultScale").unwrap_or(settings.default_scale);
        settings.spotlight = obj_bool(&map, "spotlight").unwrap_or(settings.spotlight);
        settings.motion_blur = obj_f64(&map, "motionBlur").unwrap_or(settings.motion_blur);
        if let Some(effect) =
            obj_string(&map, "effect").and_then(|value| parse_zoom_effect(&value).ok())
        {
            settings.effect = effect;
        }
    }
    settings
}

fn zoom_settings_json(settings: &ZoomSettings) -> Value {
    json!({
        "enabled": settings.enabled,
        "defaultScale": settings.default_scale,
        "spotlight": settings.spotlight,
        "motionBlur": settings.motion_blur,
        "effect": settings.effect.as_str(),
    })
}

fn zoom_json(segment: &ZoomSegment) -> Value {
    let mut value = serde_json::to_value(segment).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.insert("focusX".to_owned(), json!(segment.focus.x));
        map.insert("focusY".to_owned(), json!(segment.focus.y));
    }
    value
}

/// Dispatches the `zoom` subcommand.
pub(crate) fn run_zoom(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`zoom` needs a subcommand: list, add, update, remove, auto, settings",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => {
            let ctx = Ctx::load(globals)?;
            let zooms = ctx
                .project
                .zooms
                .clone()
                .unwrap_or_default()
                .iter()
                .map(zoom_json)
                .collect::<Vec<_>>();
            let human = if zooms.is_empty() {
                "No zoom segments.".to_owned()
            } else {
                zooms
                    .iter()
                    .filter_map(|zoom| {
                        Some(format!(
                            "{}  {:.2}s..{:.2}s  x{}",
                            zoom["id"].as_str()?,
                            zoom["start"].as_f64()?,
                            zoom["end"].as_f64()?,
                            zoom["scale"].as_f64()?
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::new(
                human,
                json!({"zooms": zooms, "count": ctx.project.zooms.as_deref().unwrap_or_default().len()}),
            ))
        }
        "add" => zoom_add(globals, &args),
        "update" => zoom_update(globals, &args),
        "remove" => zoom_remove(globals, &args),
        "auto" => zoom_auto(globals, &args),
        "settings" => zoom_settings_cmd(globals, &args),
        other => Err(usage(format!(
            "unknown zoom subcommand `{other}`; expected list, add, update, remove, auto, settings"
        ))),
    }
}

fn unit01(name: &str, value: f64) -> Result<f64, CliError> {
    if !(0.0..=1.0).contains(&value) {
        return Err(usage(format!(
            "--{name} must be between 0 and 1, got {value}"
        )));
    }
    Ok(value)
}

fn zoom_add(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let start = parse::req_f64(args, "start")?;
    let end = parse::req_f64(args, "end")?;
    parse::non_negative("start", start)?;
    if end <= start {
        return Err(usage("--end must be after --start"));
    }
    let mut ctx = Ctx::load(globals)?;
    let settings = zoom_settings(&ctx.project);
    let scale = parse::opt_f64(args, "scale")?.unwrap_or(settings.default_scale);
    if scale < 1.0 {
        return Err(usage("--scale must be >= 1"));
    }
    let mut segment = crate::inspector::pure::create_zoom_segment(start, end - start, scale);
    segment.end = end;
    if let Some(x) = parse::opt_f64(args, "x")? {
        segment.focus.x = unit01("x", x)?;
        segment.focus.mode = ZoomFocusMode::Fixed;
    }
    if let Some(y) = parse::opt_f64(args, "y")? {
        segment.focus.y = unit01("y", y)?;
        segment.focus.mode = ZoomFocusMode::Fixed;
    }
    segment.spotlight = Some(ezdit_model::ZoomSpotlight {
        enabled: settings.spotlight,
        dim: 0.5,
        radius: 0.32,
        feather: 0.2,
    });
    let mut segments = ctx.project.zooms.clone().unwrap_or_default();
    segments.push(segment.clone());
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_zooms(&before, segments);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Added zoom {} ({:.2}s..{:.2}s x{})",
            segment.id.as_str(),
            segment.start,
            segment.end,
            segment.scale
        ),
        json!({"zoom": zoom_json(&segment)}),
    ))
}

fn zoom_update(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<zoom-id>")?;
    let mut ctx = Ctx::load(globals)?;
    let id = args.positionals[0].clone();
    let mut segments = ctx.project.zooms.clone().unwrap_or_default();
    let Some(segment) = segments.iter_mut().find(|item| item.id.as_str() == id) else {
        return Err(error(format!(
            "no zoom segment `{id}` exists; run `screenfast zoom list`"
        )));
    };
    if let Some(start) = parse::opt_f64(args, "start")? {
        segment.start = parse::non_negative("start", start)?;
    }
    if let Some(end) = parse::opt_f64(args, "end")? {
        segment.end = end;
    }
    if segment.end <= segment.start {
        return Err(usage("--end must be after --start"));
    }
    if let Some(scale) = parse::opt_f64(args, "scale")? {
        if scale < 1.0 {
            return Err(usage("--scale must be >= 1"));
        }
        segment.scale = scale;
    }
    if let Some(x) = parse::opt_f64(args, "x")? {
        segment.focus.x = unit01("x", x)?;
        segment.focus.mode = ZoomFocusMode::Fixed;
    }
    if let Some(y) = parse::opt_f64(args, "y")? {
        segment.focus.y = unit01("y", y)?;
        segment.focus.mode = ZoomFocusMode::Fixed;
    }
    if let Some(effect) = args.get("effect") {
        segment.effect = if effect == "inherit" {
            None
        } else {
            Some(parse_zoom_effect(effect)?)
        };
    }
    let updated = zoom_json(segment);
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_zooms(&before, segments);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Updated zoom {id}"),
        json!({"zoom": updated}),
    ))
}

fn zoom_remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<zoom-id>")?;
    let mut ctx = Ctx::load(globals)?;
    let id = args.positionals[0].clone();
    if !ctx
        .project
        .zooms
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|segment| segment.id.as_str() == id)
    {
        return Err(error(format!(
            "no zoom segment `{id}` exists; run `screenfast zoom list`"
        )));
    }
    let mut segments = ctx.project.zooms.clone().unwrap_or_default();
    segments.retain(|segment| segment.id.as_str() != id);
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_zooms(&before, segments);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Removed zoom {id}"),
        json!({"id": id, "removed": true}),
    ))
}

fn zoom_auto(globals: &Globals, _args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let paths = ctx.paths();
    let mut total_added = 0_usize;
    let mut clips_done: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let screen_clips: Vec<ezdit_core::ClipId> = ctx
        .project
        .clips()
        .filter(|clip| clip.kind == ClipKind::Screen)
        .map(|clip| clip.id.clone())
        .collect();
    if screen_clips.is_empty() {
        return Err(error(
            "no screen clip exists to generate zoom from; import a screen recording with telemetry first",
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
            auto_zoom: true,
            keystrokes: false,
            sfx: false,
            ..Default::default()
        };
        let result = crate::flows::recording::regenerate_auto_edit(
            &ctx.project,
            clip_id,
            &telemetry,
            &options,
        );
        total_added += result.auto_zoom_added;
        clips_done.push(clip_id.as_str().to_owned());
        if let Some(warning) = result.warning {
            warnings.push(warning);
        }
        ctx.project = result.project;
    }
    if clips_done.is_empty() {
        return Err(error(
            "no telemetry was found for any screen clip; record with ScreenFast or place a telemetry sidecar in the bundle first",
        ));
    }
    ctx.project.updated_at = ezdit_model::now_iso8601();
    let saved = ctx.project.clone();
    ctx.save(saved)?;
    let zooms = ctx
        .project
        .zooms
        .clone()
        .unwrap_or_default()
        .iter()
        .map(zoom_json)
        .collect::<Vec<_>>();
    Ok(Outcome::new(
        format!(
            "Generated {total_added} auto-zoom segment(s) for {} clip(s)",
            clips_done.len()
        ),
        json!({
            "added": total_added,
            "clips": clips_done,
            "warnings": warnings,
            "zooms": zooms,
        }),
    ))
}

fn zoom_settings_cmd(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut settings = zoom_settings(&ctx.project);
    let mut changed = false;
    if let Some(enabled) = parse::opt_bool(args, "enabled")? {
        settings.enabled = enabled;
        changed = true;
    }
    if let Some(scale) = parse::opt_f64(args, "default-scale")? {
        if scale < 1.0 {
            return Err(usage("--default-scale must be >= 1"));
        }
        settings.default_scale = scale;
        changed = true;
    }
    if let Some(spotlight) = parse::opt_bool(args, "spotlight")? {
        settings.spotlight = spotlight;
        changed = true;
    }
    if let Some(effect) = args.get("effect") {
        settings.effect = parse_zoom_effect(effect)?;
        changed = true;
    }
    if let Some(motion_blur) = parse::opt_f64(args, "motion-blur")? {
        if motion_blur < 0.0 {
            return Err(usage("--motion-blur must be >= 0"));
        }
        settings.motion_blur = motion_blur;
        changed = true;
    }
    if changed {
        let mut project = ctx.project.clone();
        put_extra_object(&mut project, ZOOM_KEY, zoom_settings_json(&settings));
        project.set_zoom_effect(settings.effect);
        project.updated_at = ezdit_model::now_iso8601();
        ctx.save(project)?;
    }
    Ok(Outcome::new(
        format!(
            "zoom: enabled={} defaultScale={} spotlight={} motionBlur={} effect={}",
            settings.enabled,
            settings.default_scale,
            settings.spotlight,
            settings.motion_blur,
            settings.effect.as_str()
        ),
        json!({"settings": zoom_settings_json(&settings)}),
    ))
}

// ---------------------------------------------------------------------------
// Blur
// ---------------------------------------------------------------------------

fn blur_json(block: &BlurBlock) -> Value {
    let mut value = serde_json::to_value(block).unwrap_or(Value::Null);
    if let Some(map) = value.as_object_mut() {
        map.insert("end".to_owned(), json!(block.start + block.duration));
        map.insert("intensity".to_owned(), json!(block.strength));
        let style = block
            .extra
            .get("style")
            .and_then(Value::as_str)
            .unwrap_or("gaussian")
            .to_owned();
        map.insert("style".to_owned(), json!(style));
    }
    value
}

/// Dispatches the `blur` subcommand.
pub(crate) fn run_blur(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage(
            "`blur` needs a subcommand: list, add, update, remove",
        ));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "list" => {
            let ctx = Ctx::load(globals)?;
            let blurs = ctx
                .project
                .blurs
                .clone()
                .unwrap_or_default()
                .iter()
                .map(blur_json)
                .collect::<Vec<_>>();
            let human = if blurs.is_empty() {
                "No blur blocks.".to_owned()
            } else {
                blurs
                    .iter()
                    .filter_map(|blur| {
                        Some(format!(
                            "{}  {:.2}s..{:.2}s  ({:.2},{:.2} {:.2}x{:.2})",
                            blur["id"].as_str()?,
                            blur["start"].as_f64()?,
                            blur["end"].as_f64()?,
                            blur["x"].as_f64()?,
                            blur["y"].as_f64()?,
                            blur["width"].as_f64()?,
                            blur["height"].as_f64()?
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Outcome::new(
                human,
                json!({"blurs": blurs, "count": ctx.project.blurs.as_deref().unwrap_or_default().len()}),
            ))
        }
        "add" => blur_add(globals, &args),
        "update" => blur_update(globals, &args),
        "remove" => blur_remove(globals, &args),
        other => Err(usage(format!(
            "unknown blur subcommand `{other}`; expected list, add, update, remove"
        ))),
    }
}

fn blur_style(raw: &str) -> Result<String, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "gaussian" | "pixelate" | "solid" => Ok(raw.to_ascii_lowercase()),
        other => Err(usage(format!(
            "--style must be gaussian, pixelate or solid, got `{other}`"
        ))),
    }
}

fn blur_add(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let start = parse::non_negative("start", parse::req_f64(args, "start")?)?;
    let end = parse::req_f64(args, "end")?;
    if end <= start {
        return Err(usage("--end must be after --start"));
    }
    let x = unit01("x", parse::req_f64(args, "x")?)?;
    let y = unit01("y", parse::req_f64(args, "y")?)?;
    let width = parse::req_f64(args, "width")?;
    let height = parse::req_f64(args, "height")?;
    if !(0.0..=1.0).contains(&width) || width <= 0.0 {
        return Err(usage("--width must be between 0 and 1"));
    }
    if !(0.0..=1.0).contains(&height) || height <= 0.0 {
        return Err(usage("--height must be between 0 and 1"));
    }
    let intensity = parse::opt_f64(args, "intensity")?.unwrap_or(0.85);
    if !(0.0..=1.0).contains(&intensity) {
        return Err(usage("--intensity must be between 0 and 1"));
    }
    let style = match args.get("style") {
        Some(raw) => blur_style(raw)?,
        None => "gaussian".to_owned(),
    };
    let mut extra = serde_json::Map::new();
    extra.insert("style".to_owned(), json!(style));
    let block = BlurBlock {
        id: BlurBlockId::from(ezdit_model::fresh_id()),
        start,
        duration: end - start,
        x,
        y,
        width,
        height,
        rotation: 0.0,
        strength: intensity,
        feather: 0.12,
        radius: Some(0.22),
        follow: Default::default(),
        fade: None,
        extra,
    };
    let mut ctx = Ctx::load(globals)?;
    let mut blocks = ctx.project.blurs.clone().unwrap_or_default();
    blocks.push(block.clone());
    blocks.sort_by(|a, b| a.start.total_cmp(&b.start));
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_blurs(&before, blocks);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!(
            "Added blur {} ({:.2}s..{:.2}s)",
            block.id.as_str(),
            start,
            end
        ),
        json!({"blur": blur_json(&block)}),
    ))
}

fn blur_update(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<blur-id>")?;
    let id = args.positionals[0].clone();
    let mut ctx = Ctx::load(globals)?;
    let mut blocks = ctx.project.blurs.clone().unwrap_or_default();
    let Some(block) = blocks.iter_mut().find(|item| item.id.as_str() == id) else {
        return Err(error(format!(
            "no blur block `{id}` exists; run `screenfast blur list`"
        )));
    };
    if let Some(start) = parse::opt_f64(args, "start")? {
        block.start = parse::non_negative("start", start)?;
    }
    if let Some(end) = parse::opt_f64(args, "end")? {
        if end <= block.start {
            return Err(usage("--end must be after --start"));
        }
        block.duration = end - block.start;
    }
    if let Some(x) = parse::opt_f64(args, "x")? {
        block.x = unit01("x", x)?;
    }
    if let Some(y) = parse::opt_f64(args, "y")? {
        block.y = unit01("y", y)?;
    }
    if let Some(width) = parse::opt_f64(args, "width")? {
        if !(0.0..=1.0).contains(&width) || width <= 0.0 {
            return Err(usage("--width must be between 0 and 1"));
        }
        block.width = width;
    }
    if let Some(height) = parse::opt_f64(args, "height")? {
        if !(0.0..=1.0).contains(&height) || height <= 0.0 {
            return Err(usage("--height must be between 0 and 1"));
        }
        block.height = height;
    }
    if let Some(intensity) = parse::opt_f64(args, "intensity")? {
        if !(0.0..=1.0).contains(&intensity) {
            return Err(usage("--intensity must be between 0 and 1"));
        }
        block.strength = intensity;
    }
    if let Some(raw) = args.get("style") {
        let style = blur_style(raw)?;
        block.extra.insert("style".to_owned(), json!(style));
    }
    let updated = blur_json(block);
    blocks.sort_by(|a, b| a.start.total_cmp(&b.start));
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_blurs(&before, blocks);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Updated blur {id}"),
        json!({"blur": updated}),
    ))
}

fn blur_remove(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    args.require_positionals(1, "<blur-id>")?;
    let id = args.positionals[0].clone();
    let mut ctx = Ctx::load(globals)?;
    if !ctx
        .project
        .blurs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .any(|block| block.id.as_str() == id)
    {
        return Err(error(format!(
            "no blur block `{id}` exists; run `screenfast blur list`"
        )));
    }
    let mut blocks = ctx.project.blurs.clone().unwrap_or_default();
    blocks.retain(|block| block.id.as_str() != id);
    let before = ctx.arc();
    let next = ezdit_model::ops::set_project_blurs(&before, blocks);
    ctx.save_arc(&before, next)?;
    Ok(Outcome::new(
        format!("Removed blur {id}"),
        json!({"id": id, "removed": true}),
    ))
}

// ---------------------------------------------------------------------------
// Cursor
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CursorState {
    enabled: bool,
    style: String,
    size: f64,
    smoothing: f64,
    click_highlight: bool,
    hide_idle_seconds: f64,
    motion_blur: f64,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            enabled: false,
            style: "precise".to_owned(),
            size: 1.0,
            smoothing: 0.3,
            click_highlight: true,
            hide_idle_seconds: 1.5,
            motion_blur: 0.0,
        }
    }
}

fn cursor_style_from(project: &Project) -> Option<CursorState> {
    let clip = project
        .clips()
        .find(|clip| matches!(clip.kind, ClipKind::Screen | ClipKind::Video))?;
    let effects = clip.effects;
    Some(CursorState {
        enabled: effects.cursor,
        style: effects
            .cursor_style
            .map(|style| enum_str(&style))
            .unwrap_or_else(|| "precise".to_owned()),
        size: effects.cursor_size.unwrap_or(1.0),
        smoothing: 0.3,
        click_highlight: true,
        hide_idle_seconds: effects.cursor_idle_hide.unwrap_or(1.5),
        motion_blur: effects.motion_blur,
    })
}

fn cursor_state(project: &Project) -> CursorState {
    let mut state = cursor_style_from(project).unwrap_or_default();
    if let Some(map) = extra_object(project, CURSOR_KEY) {
        state.enabled = obj_bool(&map, "enabled").unwrap_or(state.enabled);
        if let Some(style) = obj_string(&map, "style") {
            state.style = style;
        }
        state.size = obj_f64(&map, "size").unwrap_or(state.size);
        state.smoothing = obj_f64(&map, "smoothing").unwrap_or(state.smoothing);
        state.click_highlight = obj_bool(&map, "clickHighlight").unwrap_or(state.click_highlight);
        state.hide_idle_seconds =
            obj_f64(&map, "hideIdleSeconds").unwrap_or(state.hide_idle_seconds);
        state.motion_blur = obj_f64(&map, "motionBlur").unwrap_or(state.motion_blur);
    }
    state
}

fn cursor_json(state: &CursorState) -> Value {
    json!({
        "enabled": state.enabled,
        "style": state.style,
        "size": state.size,
        "smoothing": state.smoothing,
        "clickHighlight": state.click_highlight,
        "hideIdle": state.hide_idle_seconds > 0.0,
        "hideIdleSeconds": state.hide_idle_seconds,
        "motionBlur": state.motion_blur,
    })
}

fn parse_cursor_style(raw: &str) -> Result<CursorStyle, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "precise" => Ok(CursorStyle::Precise),
        "soft" | "soft-dot" | "dot" => Ok(CursorStyle::Soft),
        "outline" => Ok(CursorStyle::Outline),
        "native" => Ok(CursorStyle::Native),
        other => Err(usage(format!(
            "--style must be precise, soft, outline or native, got `{other}`"
        ))),
    }
}

/// Dispatches the `cursor` subcommand.
pub(crate) fn run_cursor(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage("`cursor` needs a subcommand: get, set"));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "get" => {
            let ctx = Ctx::load(globals)?;
            let state = cursor_state(&ctx.project);
            Ok(Outcome::new(cursor_human(&state), cursor_json(&state)))
        }
        "set" => cursor_set(globals, &args),
        other => Err(usage(format!(
            "unknown cursor subcommand `{other}`; expected get, set"
        ))),
    }
}

fn cursor_human(state: &CursorState) -> String {
    format!(
        "cursor: enabled={} style={} size={} smoothing={} clickHighlight={} hideIdle={}s motionBlur={}",
        state.enabled,
        state.style,
        state.size,
        state.smoothing,
        state.click_highlight,
        state.hide_idle_seconds,
        state.motion_blur
    )
}

fn cursor_set(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut state = cursor_state(&ctx.project);
    let mut parsed_style: Option<CursorStyle> = None;
    if let Some(enabled) = parse::opt_bool(args, "enabled")? {
        state.enabled = enabled;
    }
    if let Some(raw) = args.get("style") {
        let style = parse_cursor_style(raw)?;
        parsed_style = Some(style);
        state.style = enum_str(&style);
    }
    if let Some(size) = parse::opt_f64(args, "size")? {
        if size <= 0.0 {
            return Err(usage("--size must be positive"));
        }
        state.size = size;
    }
    if let Some(smoothing) = parse::opt_f64(args, "smoothing")? {
        state.smoothing = unit01("smoothing", smoothing)?;
    }
    if let Some(highlight) = parse::opt_bool(args, "click-highlight")? {
        state.click_highlight = highlight;
    }
    if let Some(raw) = args.get("hide-idle") {
        state.hide_idle_seconds = match raw.trim().parse::<f64>() {
            Ok(seconds) if seconds >= 0.0 => seconds,
            Ok(seconds) => return Err(usage(format!("--hide-idle must be >= 0, got {seconds}"))),
            Err(_) => match parse::opt_bool(
                &Args::parse(&["--hide-idle".to_owned(), raw.to_owned()]).unwrap_or_default(),
                "hide-idle",
            )? {
                Some(true) => 1.5,
                Some(false) => 0.0,
                None => 1.5,
            },
        };
    }
    if let Some(motion_blur) = parse::opt_f64(args, "motion-blur")? {
        if motion_blur < 0.0 {
            return Err(usage("--motion-blur must be >= 0"));
        }
        state.motion_blur = motion_blur;
    }

    let mut project = ctx.project.clone();
    put_extra_object(&mut project, CURSOR_KEY, cursor_json(&state));
    // Mirror onto every screen/video clip, exactly like the inspector card.
    for track in &mut project.tracks {
        for clip in &mut track.clips {
            if matches!(clip.kind, ClipKind::Screen | ClipKind::Video) {
                clip.effects.cursor = state.enabled;
                if let Some(style) = parsed_style {
                    clip.effects.cursor_style = Some(style);
                }
                clip.effects.cursor_size = Some(state.size);
                clip.effects.cursor_idle_hide = Some(state.hide_idle_seconds);
                clip.effects.motion_blur = state.motion_blur;
            }
        }
    }
    project.updated_at = ezdit_model::now_iso8601();
    ctx.save(project)?;
    Ok(Outcome::new(
        cursor_human(&state),
        json!({"cursor": cursor_json(&state)}),
    ))
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct AudioState {
    master_volume: f64,
    click_volume: f64,
    click_mute: bool,
    typing_volume: f64,
    typing_mute: bool,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            master_volume: 1.0,
            click_volume: 1.0,
            click_mute: false,
            typing_volume: 1.0,
            typing_mute: false,
        }
    }
}

fn sfx_family(clip: &ezdit_model::Clip, track_name: &str) -> Option<&'static str> {
    if clip.kind != ClipKind::Audio {
        return None;
    }
    let media = clip.media_id.as_ref().map_or("", |id| id.as_str());
    let track = track_name.to_ascii_lowercase();
    if media == "sfx-typing" || track.contains("keys") {
        return Some("typing");
    }
    if media == "sfx-click" || track.contains("sfx") {
        return Some("click");
    }
    None
}

fn audio_state(project: &Project) -> AudioState {
    let mut state = AudioState::default();
    for track in &project.tracks {
        for clip in &track.clips {
            match sfx_family(clip, &track.name) {
                Some("click") => {
                    state.click_volume = clip.volume;
                    state.click_mute = clip.muted;
                }
                Some("typing") => {
                    state.typing_volume = clip.volume;
                    state.typing_mute = clip.muted;
                }
                _ => {}
            }
        }
    }
    if let Some(map) = extra_object(project, AUDIO_KEY) {
        state.master_volume = obj_f64(&map, "masterVolume").unwrap_or(state.master_volume);
        state.click_volume = obj_f64(&map, "clickVolume").unwrap_or(state.click_volume);
        state.click_mute = obj_bool(&map, "clickMute").unwrap_or(state.click_mute);
        state.typing_volume = obj_f64(&map, "typingVolume").unwrap_or(state.typing_volume);
        state.typing_mute = obj_bool(&map, "typingMute").unwrap_or(state.typing_mute);
    }
    state
}

fn audio_json(state: &AudioState) -> Value {
    json!({
        "masterVolume": state.master_volume,
        "clickVolume": state.click_volume,
        "clickMute": state.click_mute,
        "typingVolume": state.typing_volume,
        "typingMute": state.typing_mute,
    })
}

fn audio_human(state: &AudioState) -> String {
    format!(
        "audio: master={} click={}{} typing={}{}",
        state.master_volume,
        state.click_volume,
        if state.click_mute { " (muted)" } else { "" },
        state.typing_volume,
        if state.typing_mute { " (muted)" } else { "" }
    )
}

/// Dispatches the `audio` subcommand.
pub(crate) fn run_audio(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    let Some(command) = tail.first() else {
        return Err(usage("`audio` needs a subcommand: get, set, sfx-generate"));
    };
    let args = Args::parse(&tail[1..])?;
    match command.as_str() {
        "get" => {
            let ctx = Ctx::load(globals)?;
            let state = audio_state(&ctx.project);
            Ok(Outcome::new(audio_human(&state), audio_json(&state)))
        }
        "set" => audio_set(globals, &args),
        "sfx-generate" => audio_sfx_generate(globals),
        other => Err(usage(format!(
            "unknown audio subcommand `{other}`; expected get, set, sfx-generate"
        ))),
    }
}

fn audio_set(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let mut state = audio_state(&ctx.project);
    if let Some(value) = parse::opt_f64(args, "master-volume")? {
        if value < 0.0 {
            return Err(usage("--master-volume must be >= 0"));
        }
        state.master_volume = value;
    }
    if let Some(value) = parse::opt_f64(args, "click-volume")? {
        if value < 0.0 {
            return Err(usage("--click-volume must be >= 0"));
        }
        state.click_volume = value;
    }
    if let Some(value) = parse::opt_bool(args, "click-mute")? {
        state.click_mute = value;
    }
    if let Some(value) = parse::opt_f64(args, "typing-volume")? {
        if value < 0.0 {
            return Err(usage("--typing-volume must be >= 0"));
        }
        state.typing_volume = value;
    }
    if let Some(value) = parse::opt_bool(args, "typing-mute")? {
        state.typing_mute = value;
    }

    let mut project = ctx.project.clone();
    put_extra_object(&mut project, AUDIO_KEY, audio_json(&state));
    for track in &mut project.tracks {
        for clip in &mut track.clips {
            match sfx_family(clip, &track.name.clone()) {
                Some("click") => {
                    clip.volume = state.click_volume;
                    clip.muted = state.click_mute;
                }
                Some("typing") => {
                    clip.volume = state.typing_volume;
                    clip.muted = state.typing_mute;
                }
                _ => {}
            }
        }
    }
    project.updated_at = ezdit_model::now_iso8601();
    ctx.save(project)?;
    Ok(Outcome::new(
        audio_human(&state),
        json!({"audio": audio_json(&state)}),
    ))
}

fn audio_sfx_generate(globals: &Globals) -> Result<Outcome, CliError> {
    let mut ctx = Ctx::load(globals)?;
    let paths = ctx.paths();
    let mut clicks = 0_usize;
    let mut bursts = 0_usize;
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
            "no screen clip exists to generate SFX from; import a screen recording with telemetry first",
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
            keystrokes: false,
            sfx: true,
            ..Default::default()
        };
        let result = crate::flows::recording::regenerate_auto_edit(
            &ctx.project,
            clip_id,
            &telemetry,
            &options,
        );
        clicks += result.sfx_clicks;
        bursts += result.sfx_bursts;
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
    Ok(Outcome::new(
        format!("Generated {clicks} click and {bursts} typing SFX clip(s)"),
        json!({"clicks": clicks, "bursts": bursts, "warnings": warnings}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    use std::path::Path;

    fn setup(dir: &tempfile::TempDir) -> (String, String) {
        let app_data = dir.path().join("appdata");
        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Effects Demo",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let root = serde_json::from_str::<Value>(&created.stdout).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();
        (root, app_data.to_string_lossy().into_owned())
    }

    #[test]
    fn canvas_zoom_blur_cursor_and_audio_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data) = setup(&dir);

        let canvas = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "canvas",
            "set",
            "--aspect",
            "9:16",
            "--fps",
            "30",
        ]));
        assert_eq!(canvas.code, 0, "{}", canvas.stderr);
        let canvas_json: Value = serde_json::from_str(&canvas.stdout).unwrap();
        assert_eq!(canvas_json["width"], 1080);
        assert_eq!(canvas_json["height"], 1920);
        assert_eq!(canvas_json["fps"], 30.0);

        let bg = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "canvas",
            "background",
            "--kind",
            "animated",
            "--preset",
            "aurora",
            "--padding",
            "12",
            "--blur",
            "4",
        ]));
        assert_eq!(bg.code, 0, "{}", bg.stderr);
        let bg_json: Value = serde_json::from_str(&bg.stdout).unwrap();
        assert_eq!(bg_json["background"]["preset"], "aurora");
        assert_eq!(bg_json["background"]["padding"], 12.0);

        let presets = run_cli(&tokens(&["screenfast", "--json", "canvas", "presets"]));
        assert_eq!(presets.code, 0);
        let presets_json: Value = serde_json::from_str(&presets.stdout).unwrap();
        assert!(!presets_json["gradient"].as_array().unwrap().is_empty());
        assert_eq!(presets_json["image"].as_array().unwrap().len(), 8);
        assert_eq!(presets_json["video"].as_array().unwrap().len(), 4);

        let settings = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "settings",
            "--default-scale",
            "1.8",
            "--spotlight",
            "true",
        ]));
        assert_eq!(settings.code, 0, "{}", settings.stderr);

        let zoom = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "add",
            "--start",
            "1",
            "--end",
            "4",
            "--x",
            "0.25",
            "--y",
            "0.75",
        ]));
        assert_eq!(zoom.code, 0, "{}", zoom.stderr);
        let zoom_json: Value = serde_json::from_str(&zoom.stdout).unwrap();
        assert_eq!(zoom_json["zoom"]["scale"], 1.8);
        let zoom_id = zoom_json["zoom"]["id"].as_str().unwrap().to_owned();

        let zoom_updated = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "update",
            &zoom_id,
            "--scale",
            "2.2",
        ]));
        assert_eq!(zoom_updated.code, 0, "{}", zoom_updated.stderr);

        let blur = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "blur",
            "add",
            "--start",
            "0",
            "--end",
            "3",
            "--x",
            "0.4",
            "--y",
            "0.4",
            "--width",
            "0.2",
            "--height",
            "0.15",
            "--intensity",
            "0.9",
            "--style",
            "pixelate",
        ]));
        assert_eq!(blur.code, 0, "{}", blur.stderr);
        let blur_json: Value = serde_json::from_str(&blur.stdout).unwrap();
        assert_eq!(blur_json["blur"]["style"], "pixelate");
        let blur_id = blur_json["blur"]["id"].as_str().unwrap().to_owned();

        let blur_updated = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "blur",
            "update",
            &blur_id,
            "--intensity",
            "0.5",
        ]));
        assert_eq!(blur_updated.code, 0, "{}", blur_updated.stderr);

        let cursor = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "cursor",
            "set",
            "--enabled",
            "true",
            "--style",
            "soft",
            "--size",
            "1.5",
            "--smoothing",
            "0.6",
            "--click-highlight",
            "false",
            "--hide-idle",
            "2.5",
            "--motion-blur",
            "0.2",
        ]));
        assert_eq!(cursor.code, 0, "{}", cursor.stderr);
        let cursor_json: Value = serde_json::from_str(&cursor.stdout).unwrap();
        assert_eq!(cursor_json["cursor"]["style"], "soft");
        assert_eq!(cursor_json["cursor"]["hideIdleSeconds"], 2.5);

        let cursor_get = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "cursor",
            "get",
        ]));
        assert_eq!(cursor_get.code, 0);
        let cursor_get_json: Value = serde_json::from_str(&cursor_get.stdout).unwrap();
        assert_eq!(cursor_get_json["enabled"], true);

        let audio = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "audio",
            "set",
            "--master-volume",
            "0.8",
            "--click-volume",
            "0.6",
            "--typing-mute",
            "true",
        ]));
        assert_eq!(audio.code, 0, "{}", audio.stderr);
        let audio_json: Value = serde_json::from_str(&audio.stdout).unwrap();
        assert_eq!(audio_json["audio"]["masterVolume"], 0.8);
        assert_eq!(audio_json["audio"]["typingMute"], true);

        // Removals settle the counts back to zero.
        for args in [
            vec!["zoom".to_owned(), "remove".to_owned(), zoom_id.clone()],
            vec!["blur".to_owned(), "remove".to_owned(), blur_id.clone()],
        ] {
            let mut full = vec![
                "screenfast".to_owned(),
                "--app-data".to_owned(),
                app_data.clone(),
                "--project".to_owned(),
                root.clone(),
                "--json".to_owned(),
            ];
            full.extend(args);
            let removed = run_cli(&full);
            assert_eq!(removed.code, 0, "{}", removed.stderr);
        }
    }

    #[test]
    fn telemetry_generates_zoom_keys_and_sfx() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data) = setup(&dir);
        let source = dir.path().join("screen.mp4");
        std::fs::write(&source, b"fake screen video").unwrap();
        let imported = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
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

        // Turn the imported clip into a screen clip and drop a telemetry sidecar.
        let project_json_path = Path::new(&root).join("project.json");
        let mut document: Value =
            serde_json::from_str(&std::fs::read_to_string(&project_json_path).unwrap()).unwrap();
        document["tracks"][0]["clips"][0]["kind"] = json!("screen");
        std::fs::write(
            &project_json_path,
            serde_json::to_string_pretty(&document).unwrap(),
        )
        .unwrap();
        let telemetry_dir = Path::new(&root).join("telemetry");
        std::fs::create_dir_all(&telemetry_dir).unwrap();
        let telemetry = json!({
            "version": 1,
            "source": "companion",
            "width": 1920,
            "height": 1080,
            "events": [
                {"kind": "move", "t": 0.5, "x": 0.5, "y": 0.5},
                {"kind": "down", "t": 1.0, "x": 0.4, "y": 0.4, "button": "left"},
                {"kind": "up", "t": 1.08, "x": 0.4, "y": 0.4, "button": "left"},
                {"kind": "key", "t": 2.0, "key": "a", "code": "KeyA", "modifiers": {"ctrl": false, "shift": false, "alt": false, "meta": false}, "down": true},
                {"kind": "key", "t": 2.2, "key": "b", "code": "KeyB", "modifiers": {"ctrl": false, "shift": false, "alt": false, "meta": false}, "down": true},
                {"kind": "key", "t": 4.0, "key": "s", "code": "KeyS", "modifiers": {"ctrl": true, "shift": false, "alt": false, "meta": false}, "down": true}
            ]
        });
        std::fs::write(
            telemetry_dir.join(format!("{asset_id}.json")),
            telemetry.to_string(),
        )
        .unwrap();

        for sub in [
            vec!["zoom", "auto"],
            vec!["keys", "generate"],
            vec!["audio", "sfx-generate"],
        ] {
            let mut full = vec![
                "screenfast",
                "--app-data",
                &app_data,
                "--project",
                &root,
                "--json",
            ];
            full.extend(sub);
            let run = run_cli(&tokens(&full));
            assert_eq!(run.code, 0, "{} {:?}", run.stderr, full);
        }

        let zooms = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "list",
        ]));
        let zooms_json: Value = serde_json::from_str(&zooms.stdout).unwrap();
        assert!(zooms_json["count"].as_u64().unwrap() >= 1, "{zooms_json}");

        let keys = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "keys",
            "list",
        ]));
        let keys_json: Value = serde_json::from_str(&keys.stdout).unwrap();
        assert!(keys_json["count"].as_u64().unwrap() >= 1, "{keys_json}");

        let info = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "project",
            "info",
        ]));
        let info_json: Value = serde_json::from_str(&info.stdout).unwrap();
        // Click SFX clip landed on the generated SFX track (typing SFX is off by default).
        assert!(info_json["clipCount"].as_u64().unwrap() >= 2, "{info_json}");
    }

    #[test]
    fn validation_errors_are_usage_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (root, app_data) = setup(&dir);

        let bad_aspect = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "canvas",
            "set",
            "--aspect",
            "21:9",
        ]));
        assert_eq!(bad_aspect.code, 2);

        let bad_zoom = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "add",
            "--start",
            "5",
            "--end",
            "2",
        ]));
        assert_eq!(bad_zoom.code, 2);

        let bad_blur = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "blur",
            "add",
            "--start",
            "0",
            "--end",
            "1",
            "--x",
            "2",
            "--y",
            "0.5",
            "--width",
            "0.2",
            "--height",
            "0.2",
        ]));
        assert_eq!(bad_blur.code, 2);

        // Zoom auto without telemetry/screen clips is a runtime error.
        let auto = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            &app_data,
            "--project",
            &root,
            "--json",
            "zoom",
            "auto",
        ]));
        assert_eq!(auto.code, 1);
    }
}
