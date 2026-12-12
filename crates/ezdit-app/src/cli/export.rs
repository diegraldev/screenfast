//! `screenfast export …` commands (probe + headless render).

use std::path::PathBuf;
use std::sync::Arc;

use ezdit_export::{
    ExportFormat, ExportHardwarePreference, ExportQuality, ExportSettings, ExportTarget,
};
use serde_json::json;

use super::parse;
use super::parse::{Args, CliError, usage};
use super::{Ctx, Globals, Outcome, error};

/// Dispatches the `export` subcommand, including the `export --output …` shorthand.
pub(crate) fn run(globals: &Globals, tail: &[String]) -> Result<Outcome, CliError> {
    match tail.first().map(String::as_str) {
        Some("probe") => {
            let args = Args::parse(&tail[1..])?;
            probe(&args)
        }
        Some("run") => {
            let args = Args::parse(&tail[1..])?;
            run_export(globals, &args)
        }
        // Shorthand: `screenfast export --project p --output f …`
        Some(first) if first.starts_with("--") => {
            let args = Args::parse(tail)?;
            run_export(globals, &args)
        }
        Some(other) => Err(usage(format!(
            "unknown export subcommand `{other}`; expected probe, run, or `export --output <file>`"
        ))),
        None => Err(usage(
            "`export` needs a subcommand: probe, run (or pass --output <file> directly)",
        )),
    }
}

fn probe(_args: &Args) -> Result<Outcome, CliError> {
    let options = ezdit_export::CapabilityOptions {
        full_probe: Some(true),
        ..Default::default()
    };
    let capabilities = ezdit_export::probe_capabilities(&options);
    let to_json = |plan: &ezdit_export::ProbedCodecPlan| {
        json!({
            "container": super::enum_str(&plan.container),
            "videoCodec": plan.video_codec,
            "encoder": plan.encoder,
            "audioCodec": plan.audio_codec,
            "label": plan.label,
            "videoSupported": plan.video_supported,
            "audioSupported": plan.audio_supported,
            "hardwareAcceleration": plan.hardware_acceleration,
        })
    };
    let payload = json!({
        "available": capabilities.available,
        "chosen": capabilities.chosen.as_ref().map(&to_json),
        "candidates": capabilities.candidates.iter().map(&to_json).collect::<Vec<_>>(),
        "fallbacks": capabilities.fallbacks.iter().map(&to_json).collect::<Vec<_>>(),
        "notes": capabilities.notes,
    });
    let human = if capabilities.available {
        match &capabilities.chosen {
            Some(chosen) => format!(
                "Encoder available: {} ({}) · {} candidate(s)",
                chosen.label,
                chosen.encoder,
                capabilities.candidates.len()
            ),
            None => "Encoders probed.".to_owned(),
        }
    } else {
        "No usable encoder was found on this machine.".to_owned()
    };
    Ok(Outcome::new(human, payload))
}

fn export_format(raw: &str) -> Result<ExportFormat, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "auto" => Ok(ExportFormat::Auto),
        "mp4" => Ok(ExportFormat::Mp4),
        "webm" => Ok(ExportFormat::Webm),
        "gif" => Ok(ExportFormat::Gif),
        other => Err(usage(format!(
            "--format must be auto, mp4, webm or gif, got `{other}`"
        ))),
    }
}

fn export_quality(raw: &str) -> Result<ExportQuality, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "low" => Ok(ExportQuality::Low),
        "medium" => Ok(ExportQuality::Medium),
        "high" => Ok(ExportQuality::High),
        "lossless" | "very-high" | "very_high" => Ok(ExportQuality::VeryHigh),
        other => Err(usage(format!(
            "--quality must be low, medium, high or lossless, got `{other}`"
        ))),
    }
}

fn export_hw(raw: &str) -> Result<ExportHardwarePreference, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "auto" => Ok(ExportHardwarePreference::Auto),
        "hardware" | "hw" => Ok(ExportHardwarePreference::PreferHardware),
        "software" | "sw" => Ok(ExportHardwarePreference::PreferSoftware),
        other => Err(usage(format!(
            "--hw must be auto, hardware or software, got `{other}`"
        ))),
    }
}

/// One resolved export preset (mirrors the GUI preset tiles).
struct ExportPreset {
    width: u32,
    height: u32,
    fps: f64,
    format: Option<ExportFormat>,
}

fn export_preset(raw: &str) -> Result<ExportPreset, CliError> {
    match raw.to_ascii_lowercase().as_str() {
        "1080p" => Ok(ExportPreset {
            width: 1920,
            height: 1080,
            fps: 60.0,
            format: None,
        }),
        "720p" => Ok(ExportPreset {
            width: 1280,
            height: 720,
            fps: 30.0,
            format: None,
        }),
        "4k" => Ok(ExportPreset {
            width: 3840,
            height: 2160,
            fps: 30.0,
            format: None,
        }),
        "vertical" => Ok(ExportPreset {
            width: 1080,
            height: 1920,
            fps: 60.0,
            format: None,
        }),
        "square" => Ok(ExportPreset {
            width: 1080,
            height: 1080,
            fps: 60.0,
            format: None,
        }),
        "gif" => Ok(ExportPreset {
            width: 1280,
            height: 720,
            fps: 15.0,
            format: Some(ExportFormat::Gif),
        }),
        other => Err(usage(format!(
            "--preset must be 1080p, 720p, 4k, vertical, square or gif, got `{other}`"
        ))),
    }
}

fn run_export(globals: &Globals, args: &Args) -> Result<Outcome, CliError> {
    let output_raw = args
        .get("output")
        .ok_or_else(|| usage("--output <file> is required for export run"))?
        .to_owned();
    let output = PathBuf::from(&output_raw);

    let ctx = Ctx::load(globals)?;
    if ctx.project.clips().next().is_none() {
        return Err(error(
            "nothing to export: this project has no clips; import or record media first",
        ));
    }

    let preset = match args.get("preset") {
        Some(raw) => Some(export_preset(raw)?),
        None => None,
    };
    let width = parse::opt_u32(args, "width")?
        .filter(|value| *value > 0)
        .or_else(|| preset.as_ref().map(|preset| preset.width));
    let height = parse::opt_u32(args, "height")?
        .filter(|value| *value > 0)
        .or_else(|| preset.as_ref().map(|preset| preset.height));
    if args.get("width").is_some() && width.is_none() {
        return Err(usage("--width must be positive"));
    }
    if args.get("height").is_some() && height.is_none() {
        return Err(usage("--height must be positive"));
    }
    let fps = parse::opt_f64(args, "fps")?.or_else(|| preset.as_ref().map(|preset| preset.fps));
    if let Some(fps) = fps
        && fps <= 0.0
    {
        return Err(usage("--fps must be positive"));
    }
    let format = match args.get("format") {
        Some(raw) => Some(export_format(raw)?),
        None => preset.as_ref().and_then(|preset| preset.format),
    };
    let quality = match args.get("quality") {
        Some(raw) => Some(export_quality(raw)?),
        None => None,
    };
    let hw = match args.get("hw") {
        Some(raw) => Some(export_hw(raw)?),
        None => None,
    };
    let export_captions =
        (args.has("captions-srt") || !ctx.project.captions.is_empty()).then_some(true);

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| error(format!("could not create {}: {e}", parent.display())))?;
    }
    let filename = output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export.mp4".to_owned());

    let settings = ExportSettings {
        width,
        height,
        fps,
        format,
        quality,
        hardware_acceleration: hw,
        filename: Some(filename),
        target: Some(ExportTarget::File {
            path: output.clone(),
        }),
        export_captions,
        ..Default::default()
    };

    // Lean sequential export cache, matching `export_bench`: export only
    // ever needs the current frame plus a small decode-ahead ring, never the
    // 192 MiB random-access seek cache the interactive preview uses.
    let engine = Arc::new(ezdit_media::MediaEngine::new(
        ezdit_media::MediaEngineOptions {
            max_frame_bytes: 32 * 1024 * 1024,
            max_frame_entries: 16,
            look_ahead_frames: 6,
        },
    ));
    super::text::register_project_assets(&engine, &ctx);
    // Webcam background blur: prepare offline mattes on this thread (the CLI
    // has no UI thread to protect, but segmentation still stays off the
    // encode path). A missing model fails the export loudly here instead of
    // silently writing a sharp webcam.
    let matte_source = crate::engines::export_matte_source(
        &engine,
        &ctx.project,
        &ctx.app_data.join("models"),
        &Arc::new(std::sync::atomic::AtomicBool::new(false)),
        |_| {},
    )
    .map_err(|e| error(format!("Background blur: {e}")))?;
    let media = crate::engines::EngineExportMedia::new(engine);
    let callbacks = ezdit_export::ExportCallbacks {
        on_progress: None,
        on_phase: None,
        on_warning: None,
    };
    let options = ezdit_export::ExportOptions {
        settings,
        media: &media,
        matte_source: if matte_source.is_empty() {
            None
        } else {
            Some(&matte_source)
        },
        cursor: None,
        cancel: None,
        scratch_dir: None,
    };
    let project = ctx.project.clone();
    let result = ezdit_export::export_project(&project, &options, &callbacks)
        .map_err(|e| error(format!("{e}")))?;

    // Exporting with --captions-srt: the engine already wrote the sidecar when
    // export_captions was set; make sure the flag alone also guarantees one.
    let subtitle_path = result.subtitle_path.clone().or_else(|| {
        result
            .path
            .with_extension("srt")
            .is_file()
            .then(|| result.path.with_extension("srt"))
    });

    Ok(Outcome::new(
        format!(
            "Exported {} ({}x{} · {} frames · {} bytes in {:.1}s)",
            result.path.display(),
            result.width,
            result.height,
            result.frames,
            result.bytes,
            result.milliseconds as f64 / 1000.0
        ),
        json!({
            "path": result.path.to_string_lossy(),
            "filename": result.filename,
            "container": super::enum_str(&result.container),
            "codec": result.codec,
            "audioCodec": result.audio_codec,
            "mimeType": result.mime_type,
            "width": result.width,
            "height": result.height,
            "fps": result.fps,
            "frames": result.frames,
            "durationSeconds": result.duration_seconds,
            "bytes": result.bytes,
            "milliseconds": result.milliseconds,
            "warnings": result.warnings,
            "subtitlePath": subtitle_path.map(|path| path.to_string_lossy().into_owned()),
            "projectId": ctx.project.id.as_str(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use crate::cli::run_cli;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn probe_reports_capabilities_as_json() {
        let run = run_cli(&tokens(&["screenfast", "--json", "export", "probe"]));
        assert_eq!(run.code, 0, "{}", run.stderr);
        let json: Value = serde_json::from_str(&run.stdout).unwrap();
        assert!(json.get("candidates").is_some());
        assert!(json.get("available").is_some());
    }

    #[test]
    fn real_mp4_and_gif_exports() {
        // Generate a real 1 s test video with the system ffmpeg; skip cleanly
        // when ffmpeg is not installed (probe fallback covers the other path).
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.mp4");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x240:rate=10",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                source.to_str().unwrap(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let Ok(status) = generated else {
            return;
        };
        if !status.success() {
            return;
        }

        let app_data = dir.path().join("appdata");
        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Real Export",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let root = serde_json::from_str::<Value>(&created.stdout).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();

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
        // Real probe metadata (not the extension fallback) drove placement.
        assert!(
            imported_json["metadata"]["duration"].as_f64().unwrap() > 0.5,
            "{imported_json}"
        );

        let mp4 = dir.path().join("out.mp4");
        let exported = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "export",
            "run",
            "--output",
            mp4.to_str().unwrap(),
            "--width",
            "320",
            "--height",
            "240",
            "--fps",
            "10",
            "--quality",
            "high",
            "--hw",
            "software",
        ]));
        assert_eq!(exported.code, 0, "{}", exported.stderr);
        let exported_json: Value = serde_json::from_str(&exported.stdout).unwrap();
        assert_eq!(exported_json["container"], "mp4");
        assert!(mp4.is_file(), "mp4 exists");
        assert!(
            std::fs::metadata(&mp4).unwrap().len() > 1024,
            "mp4 non-trivial"
        );

        let gif = dir.path().join("out.gif");
        let exported_gif = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "export",
            "--output",
            gif.to_str().unwrap(),
            "--preset",
            "gif",
        ]));
        assert_eq!(exported_gif.code, 0, "{}", exported_gif.stderr);
        let gif_json: Value = serde_json::from_str(&exported_gif.stdout).unwrap();
        assert_eq!(gif_json["container"], "gif");
        assert!(gif.is_file(), "gif exists");
        assert!(
            std::fs::metadata(&gif).unwrap().len() > 1024,
            "gif non-trivial"
        );
    }

    #[test]
    fn export_without_output_is_a_usage_error() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("appdata");
        let created = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--json",
            "project",
            "create",
            "Export Demo",
        ]));
        assert_eq!(created.code, 0, "{}", created.stderr);
        let root = serde_json::from_str::<Value>(&created.stdout).unwrap()["path"]
            .as_str()
            .unwrap()
            .to_owned();

        let missing_output = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "export",
            "run",
        ]));
        assert_eq!(missing_output.code, 2);

        // Empty project (no clips) cannot export.
        let empty = run_cli(&tokens(&[
            "screenfast",
            "--app-data",
            app_data.to_str().unwrap(),
            "--project",
            &root,
            "--json",
            "export",
            "run",
            "--output",
            dir.path().join("out.mp4").to_str().unwrap(),
        ]));
        assert_eq!(empty.code, 1);
    }
}
