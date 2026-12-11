//! Pure export planning: size, range, frame count, bitrate, crop and filenames.
//!
//! Ported from `src/engine/export/plan.ts`. Every function here is deterministic and free of I/O,
//! so the dialog, capability probing and the export loop all agree on one plan.

use ezdit_autoedit::types::ZoomPlan;
use ezdit_autoedit::{ReframeKeyframe, camera_at, reframe_size, sample_reframe};
use ezdit_model::{Project, ZoomSegment};
use serde::{Deserialize, Serialize};

use crate::{
    CapabilityOptions, ExportAspect, ExportContainer, ExportError, ExportFormat, ExportQuality,
    ExportSettings,
};

/// Resolved output size.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSize {
    pub width: u32,
    pub height: u32,
    pub aspect: f64,
}

/// Timeline range an export covers.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRangePlan {
    pub start: f64,
    pub end: f64,
    pub duration: f64,
}

/// Audio settings after defaults and clamping.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedAudioSettings {
    pub enabled: bool,
    pub bitrate: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub master_volume: f64,
    pub chunk_seconds: f64,
    pub decode_seconds: f64,
}

/// A rectangle in project pixels.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Time-varying crop for 9:16 and 1:1 exports.
#[derive(Clone, Debug)]
pub struct CropSampler {
    source_width: f64,
    source_height: f64,
    aspect: f64,
    keyframes: Option<Vec<ReframeKeyframe>>,
    scratch: ReframeKeyframe,
}

impl CropSampler {
    /// Samples the crop at a timeline time.
    #[must_use]
    pub fn sample(&mut self, time: f64) -> CropBox {
        let source_width = self.source_width;
        let source_height = self.source_height;
        let aspect = self.aspect;
        let Some(keyframes) = self.keyframes.as_deref() else {
            return centred_crop(source_width, source_height, aspect);
        };
        if keyframes.is_empty() {
            return centred_crop(source_width, source_height, aspect);
        }
        self.scratch = sample_reframe(keyframes, time);
        let width_px = (self.scratch.w * source_width)
            .min(self.scratch.h * source_height * aspect)
            .max(1.0);
        let fitted = fit_crop_to_source(width_px, width_px / aspect, source_width, source_height);
        let centre_x = clamp(self.scratch.cx * source_width, 0.0, source_width);
        let centre_y = clamp(self.scratch.cy * source_height, 0.0, source_height);
        CropBox {
            x: clamp(
                centre_x - fitted.0 / 2.0,
                0.0,
                (source_width - fitted.0).max(0.0),
            ),
            y: clamp(
                centre_y - fitted.1 / 2.0,
                0.0,
                (source_height - fitted.1).max(0.0),
            ),
            width: fitted.0,
            height: fitted.1,
        }
    }
}

/// A complete, resolved export plan.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct ExportPlan {
    pub width: u32,
    pub height: u32,
    pub aspect: f64,
    pub start: f64,
    pub end: f64,
    pub duration: f64,
    pub fps: f64,
    pub frames: u64,
    pub frame_duration: f64,
    pub reframe: Option<Vec<ReframeKeyframe>>,
    pub crop: CropBox,
    pub container: ExportContainer,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio: bool,
    pub video_bitrate: u64,
    pub audio_bitrate: u64,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub estimated_bytes: u64,
}

const BITS_PER_PIXEL_LOW: f64 = 0.04;
const BITS_PER_PIXEL_MEDIUM: f64 = 0.07;
const BITS_PER_PIXEL_HIGH: f64 = 0.1;
const BITS_PER_PIXEL_VERY_HIGH: f64 = 0.14;
const MIN_VIDEO_BITRATE: f64 = 1_000_000.0;
const MAX_VIDEO_BITRATE: f64 = 80_000_000.0;

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if !value.is_finite() {
        return min;
    }
    value.max(min).min(max)
}

fn finite(value: Option<f64>, fallback: f64) -> f64 {
    match value {
        Some(value) if value.is_finite() => value,
        _ => fallback,
    }
}

/// Rounds to the nearest multiple of four, which NV12 packing and H.264 both need.
#[must_use]
pub fn round_dimension(value: f64) -> u32 {
    let rounded = value.round().max(4.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let mut result = rounded as u32;
    let remainder = result % 4;
    if remainder != 0 {
        result -= remainder;
    }
    result.max(4)
}

/// Returns the project aspect ratio unless the settings override it.
#[must_use]
pub fn aspect_ratio(aspect: Option<ExportAspect>, project: &Project) -> f64 {
    match aspect {
        None | Some(ExportAspect::Source) => {
            f64::from(project.canvas.width.max(1)) / f64::from(project.canvas.height.max(1))
        }
        Some(ExportAspect::Wide) => 16.0 / 9.0,
        Some(ExportAspect::Vertical) => 9.0 / 16.0,
        Some(ExportAspect::Square) => 1.0,
    }
}

/// Resolves the output size from explicit dimensions, a named resolution or the canvas.
#[must_use]
pub fn resolve_export_size(project: &Project, settings: &ExportSettings) -> ExportSize {
    let aspect = aspect_ratio(settings.aspect, project);
    let explicit_width = settings.width;
    let explicit_height = settings.height;

    let (width, height) = match (explicit_width, explicit_height) {
        (Some(width), Some(height)) => (
            round_dimension(f64::from(width)),
            round_dimension(f64::from(height)),
        ),
        (Some(width), None) => {
            let width = round_dimension(f64::from(width));
            (width, round_dimension(f64::from(width) / aspect))
        }
        (None, Some(height)) => {
            let height = round_dimension(f64::from(height));
            (round_dimension(f64::from(height) * aspect), height)
        }
        (None, None) => {
            let preset = settings.resolution.filter(|_| {
                settings
                    .aspect
                    .is_some_and(|aspect| aspect != ExportAspect::Source)
            });
            if let Some(preset) = preset {
                let (short, long) = preset.dimensions();
                if aspect < 1.0 {
                    (short, long)
                } else if (aspect - 1.0).abs() < 1e-9 {
                    (short, short)
                } else {
                    (long, short)
                }
            } else if aspect >= 1.0 {
                let height = round_dimension(f64::from(project.canvas.height));
                (round_dimension(f64::from(height) * aspect), height)
            } else {
                let width = round_dimension(f64::from(project.canvas.height));
                (width, round_dimension(f64::from(width) / aspect))
            }
        }
    };

    ExportSize {
        width: width.max(4),
        height: height.max(4),
        aspect: f64::from(width.max(1)) / f64::from(height.max(1)),
    }
}

/// Validates and clamps the export frame rate.
pub fn normalize_fps(fps: Option<f64>, fallback: f64) -> Result<f64, ExportError> {
    let value = finite(fps, fallback);
    if value <= 0.0 || value.is_nan() {
        return Err(ExportError::InvalidFps);
    }
    Ok((clamp(value, 1.0, 240.0) * 1000.0).round() / 1000.0)
}

/// Clamps a requested range to the project and rejects an empty one.
pub fn resolve_export_range(
    project: &Project,
    range: Option<crate::ExportRange>,
) -> Result<ExportRangePlan, ExportError> {
    let total = project.duration();
    let start = clamp(finite(range.and_then(|range| range.start), 0.0), 0.0, total);
    let end = clamp(finite(range.and_then(|range| range.end), total), 0.0, total);
    if end <= start {
        return Err(ExportError::InvalidRange);
    }
    Ok(ExportRangePlan {
        start,
        end,
        duration: end - start,
    })
}

/// Number of output frames; the last frame may extend past the end by less than one frame.
#[must_use]
pub fn frame_count(duration: f64, fps: f64) -> u64 {
    if duration <= 0.0 || fps <= 0.0 {
        return 1;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let frames = (duration * fps - 1e-6).ceil() as u64;
    frames.max(1)
}

/// Keyframe interval in seconds. Defaults to two seconds, the dialog's default.
#[must_use]
pub fn resolve_key_frame_interval(settings: &ExportSettings, _plan: &ExportPlan) -> f64 {
    settings.key_frame_interval.unwrap_or(2.0).max(0.25)
}

/// Resolves audio encoding settings from the export settings.
#[must_use]
pub fn resolve_audio_settings(settings: &ExportSettings) -> ResolvedAudioSettings {
    let enabled = settings.audio.unwrap_or(true);
    let audio = settings.audio_settings.unwrap_or_default();
    let channels = match audio.channels {
        Some(channels) => channels.clamp(1, 8),
        None => 2,
    };
    let default_bitrate = if channels == 1 { 128_000 } else { 192_000 };
    ResolvedAudioSettings {
        enabled,
        bitrate: match audio.bitrate {
            Some(bitrate) => bitrate.clamp(32_000, 512_000),
            None => default_bitrate,
        },
        sample_rate: match audio.sample_rate {
            Some(rate) => rate.clamp(8_000, 192_000),
            None => 48_000,
        },
        channels,
        master_volume: clamp(finite(audio.master_volume, 1.0), 0.0, 8.0),
        chunk_seconds: clamp(finite(audio.chunk_seconds, 0.5), 0.05, 10.0),
        decode_seconds: clamp(finite(audio.decode_seconds, 8.0), 0.25, 30.0),
    }
}

/// True when at least one audible clip contributes audio inside the range.
#[must_use]
pub fn has_audible_audio(project: &Project, start: f64, end: f64) -> bool {
    if end <= start {
        return false;
    }
    !ezdit_audio::plan::plan_audio_window(project, start, end - start)
        .clips
        .is_empty()
}

/// Builds a centred crop that exactly matches the output aspect.
fn centred_crop(source_width: f64, source_height: f64, aspect: f64) -> CropBox {
    let (w, h) = reframe_size(source_width, source_height, aspect);
    let fitted = fit_crop_to_source(
        w * source_width,
        h * source_height,
        source_width,
        source_height,
    );
    CropBox {
        x: (source_width - fitted.0) / 2.0,
        y: (source_height - fitted.1) / 2.0,
        width: fitted.0,
        height: fitted.1,
    }
}

fn fit_crop_to_source(
    width: f64,
    height: f64,
    source_width: f64,
    source_height: f64,
) -> (f64, f64) {
    let aspect = if height > 0.0 { width / height } else { 1.0 };
    let mut crop_width = width.max(2.0);
    let mut crop_height = height.max(2.0);
    if crop_width / crop_height > aspect {
        crop_width = crop_height * aspect;
    } else {
        crop_height = crop_width / aspect;
    }
    if crop_width > source_width {
        crop_width = source_width;
        crop_height = crop_width / aspect;
    }
    if crop_height > source_height {
        crop_height = source_height;
        crop_width = crop_height * aspect;
    }
    (crop_width.max(1.0), crop_height.max(1.0))
}

/// Builds a crop sampler. `None` keyframes keep the crop centred.
#[must_use]
pub fn create_crop_sampler(
    project: &Project,
    _width: u32,
    _height: u32,
    keyframes: Option<&[ReframeKeyframe]>,
) -> CropSampler {
    let source_width = f64::from(project.canvas.width.max(1));
    let source_height = f64::from(project.canvas.height.max(1));
    let aspect = source_width / source_height;
    CropSampler {
        source_width,
        source_height,
        aspect,
        keyframes: keyframes.map(<[ReframeKeyframe]>::to_vec),
        scratch: ReframeKeyframe {
            t: 0.0,
            cx: 0.5,
            cy: 0.5,
            w: 1.0,
            h: 1.0,
        },
    }
}

/// Builds a crop sampler for a concrete output aspect.
#[must_use]
pub fn create_crop_sampler_for_aspect(
    project: &Project,
    aspect: f64,
    keyframes: Option<&[ReframeKeyframe]>,
) -> CropSampler {
    let source_width = f64::from(project.canvas.width.max(1));
    let source_height = f64::from(project.canvas.height.max(1));
    let keyframes = keyframes.map(<[ReframeKeyframe]>::to_vec);
    CropSampler {
        source_width,
        source_height,
        aspect: if aspect.is_finite() && aspect > 0.0 {
            aspect
        } else {
            source_width / source_height
        },
        keyframes,
        scratch: ReframeKeyframe {
            t: 0.0,
            cx: 0.5,
            cy: 0.5,
            w: 1.0,
            h: 1.0,
        },
    }
}

/// Samples zoom focus into a crop path. Mirrors `buildAutoReframe`.
#[must_use]
pub fn build_auto_reframe(
    zooms: Option<&[ZoomSegment]>,
    duration: f64,
    source_width: f64,
    source_height: f64,
    target_aspect: f64,
    sample_rate: f64,
) -> Vec<ReframeKeyframe> {
    let Some(zooms) = zooms else {
        return Vec::new();
    };
    if zooms.is_empty() || duration <= 0.0 {
        return Vec::new();
    }
    let (w, h) = reframe_size(source_width, source_height, target_aspect);
    let rate = clamp(sample_rate, 2.0, 120.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = ((duration * rate).ceil() as usize + 1).max(2);
    let plan = ZoomPlan {
        default_effect: ezdit_model::ZoomEffect::Classic,
        segments: zooms.to_vec(),
        keyframes: Vec::new(),
        duration,
        cursor: ezdit_autoedit::types::CursorPath::default(),
    };
    let mut camera = ezdit_autoedit::types::CameraState::default();
    let mut frames = Vec::with_capacity(count);
    for index in 0..count {
        #[allow(clippy::cast_precision_loss)]
        let t = (index as f64 / rate).min(duration);
        camera_at(&plan, t, &mut camera);
        let zoomed = camera.scale > 1.02;
        frames.push(ReframeKeyframe {
            t,
            cx: if zoomed { camera.cx } else { 0.5 },
            cy: if zoomed { camera.cy } else { 0.5 },
            w,
            h,
        });
    }
    frames
}

/// Resolves the reframe choice into crop keyframes.
#[must_use]
pub fn create_export_reframe(
    project: &Project,
    width: u32,
    height: u32,
    reframe: Option<&crate::ReframeChoice>,
) -> Option<Vec<ReframeKeyframe>> {
    match reframe {
        None => None,
        Some(crate::ReframeChoice::Mode(mode)) if mode == "auto" => {
            let aspect = f64::from(width.max(1)) / f64::from(height.max(1));
            let frames = build_auto_reframe(
                project.zooms.as_deref(),
                project.duration(),
                f64::from(project.canvas.width.max(1)),
                f64::from(project.canvas.height.max(1)),
                aspect,
                10.0,
            );
            (!frames.is_empty()).then_some(frames)
        }
        Some(crate::ReframeChoice::Keyframes(frames)) => Some(frames.clone()),
        Some(crate::ReframeChoice::Mode(_)) => None,
    }
}

/// Bitrate estimate for a quality preset.
#[must_use]
pub fn estimate_video_bitrate(width: u32, height: u32, fps: f64, quality: ExportQuality) -> u64 {
    let bits_per_pixel = match quality {
        ExportQuality::Low | ExportQuality::Draft => BITS_PER_PIXEL_LOW,
        ExportQuality::Medium => BITS_PER_PIXEL_MEDIUM,
        ExportQuality::Balanced => BITS_PER_PIXEL_HIGH,
        ExportQuality::High => BITS_PER_PIXEL_HIGH,
        ExportQuality::VeryHigh | ExportQuality::Best => BITS_PER_PIXEL_VERY_HIGH,
    };
    let raw = f64::from(width.max(1)) * f64::from(height.max(1)) * fps.max(1.0) * bits_per_pixel;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rounded = (clamp(raw, MIN_VIDEO_BITRATE, MAX_VIDEO_BITRATE) / 1000.0).round() as u64 * 1000;
    rounded
}

/// Applies an explicit bitrate when the settings carry one.
#[must_use]
pub fn resolve_video_bitrate(
    bitrate: Option<u64>,
    width: u32,
    height: u32,
    fps: f64,
    quality: ExportQuality,
) -> u64 {
    match bitrate {
        Some(bitrate) if bitrate > 0 => {
            #[allow(clippy::cast_precision_loss)]
            let clamped = (bitrate as f64).clamp(100_000.0, MAX_VIDEO_BITRATE);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let rounded = (clamped / 1000.0).round() as u64 * 1000;
            rounded
        }
        _ => estimate_video_bitrate(width, height, fps, quality),
    }
}

/// Rough output size before muxing, for the dialog estimate.
#[must_use]
pub fn estimate_export_bytes(
    video_bitrate: u64,
    audio_bitrate: u64,
    duration: f64,
    audio: bool,
) -> u64 {
    let bits = video_bitrate.saturating_add(if audio { audio_bitrate } else { 0 });
    let bytes = (bits as f64 / 8.0) * duration.max(0.0) * 1.02;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let bytes = bytes.ceil() as u64;
    bytes.saturating_add(128 * 1024)
}

/// Settings the capability prober needs, derived from a concrete plan.
#[must_use]
pub fn capability_options(plan: &ExportPlan, settings: &ExportSettings) -> CapabilityOptions {
    CapabilityOptions {
        width: Some(plan.width),
        height: Some(plan.height),
        fps: Some(plan.fps),
        bitrate: Some(plan.video_bitrate),
        format: settings.format,
        quality: settings.quality,
        hardware_acceleration: settings.hardware_acceleration,
        audio: Some(plan.audio),
        audio_bitrate: Some(plan.audio_bitrate),
        audio_sample_rate: Some(plan.audio_sample_rate),
        audio_channels: Some(plan.audio_channels),
        key_frame_interval: settings.key_frame_interval,
        // Lazy probing: the export path only needs the first verified encoder.
        full_probe: None,
    }
}

/// GIF exports are capped at 15 fps: crisp enough for demos, small enough for READMEs.
pub const GIF_MAX_FPS: f64 = 15.0;
/// GIF exports are capped at a 720p long edge (1280 px), whatever the preset asked for.
pub const GIF_MAX_LONG_EDGE: u32 = 1280;

/// Caps a size to the GIF long-edge limit, preserving aspect.
#[must_use]
pub fn cap_gif_size(width: u32, height: u32) -> (u32, u32) {
    let long_edge = width.max(height);
    if long_edge <= GIF_MAX_LONG_EDGE {
        return (width, height);
    }
    let scale = f64::from(GIF_MAX_LONG_EDGE) / f64::from(long_edge);
    (
        round_dimension(f64::from(width) * scale),
        round_dimension(f64::from(height) * scale),
    )
}

/// Pure planning step used by the dialog and by [`crate::export_project`].
pub fn plan_export(
    project: &Project,
    settings: &ExportSettings,
) -> Result<ExportPlan, ExportError> {
    let container = match settings.format {
        Some(ExportFormat::Gif) => ExportContainer::Gif,
        Some(ExportFormat::Webm) => ExportContainer::Webm,
        _ => ExportContainer::Mp4,
    };
    let is_gif = container == ExportContainer::Gif;
    let size = resolve_export_size(project, settings);
    let (width, height) = if is_gif {
        cap_gif_size(size.width, size.height)
    } else {
        (size.width, size.height)
    };
    let size = ExportSize {
        width,
        height,
        aspect: f64::from(width.max(1)) / f64::from(height.max(1)),
    };
    let range = resolve_export_range(project, settings.range)?;
    let fps = normalize_fps(settings.fps, project.canvas.fps)?;
    let fps = if is_gif { fps.min(GIF_MAX_FPS) } else { fps };
    let frames = frame_count(range.duration, fps);
    let audio_settings = resolve_audio_settings(settings);
    // A GIF has no audio track.
    let audio =
        !is_gif && audio_settings.enabled && has_audible_audio(project, range.start, range.end);
    let video_bitrate = resolve_video_bitrate(
        settings.bitrate,
        size.width,
        size.height,
        fps,
        settings.quality.unwrap_or_default(),
    );
    let reframe =
        create_export_reframe(project, size.width, size.height, settings.reframe.as_ref());
    let mut crop_sampler = create_crop_sampler_for_aspect(project, size.aspect, reframe.as_deref());
    let crop = crop_sampler.sample(range.start);

    Ok(ExportPlan {
        width: size.width,
        height: size.height,
        aspect: size.aspect,
        start: range.start,
        end: range.end,
        duration: range.duration,
        fps,
        frames,
        frame_duration: 1.0 / fps,
        reframe,
        crop,
        container,
        video_codec: None,
        audio_codec: None,
        audio,
        video_bitrate,
        audio_bitrate: audio_settings.bitrate,
        audio_sample_rate: audio_settings.sample_rate,
        audio_channels: audio_settings.channels,
        estimated_bytes: estimate_export_bytes(
            video_bitrate,
            audio_settings.bitrate,
            range.duration,
            audio,
        ),
    })
}

/// Attaches the probed codec choice and recomputes the size estimate.
#[must_use]
pub fn apply_codec_selection(plan: &ExportPlan, selection: &crate::ProbedCodecPlan) -> ExportPlan {
    let mut next = plan.clone();
    next.container = selection.container;
    next.video_codec = Some(selection.video_codec.clone());
    let audio = plan.audio && selection.audio_codec.is_some();
    next.audio_codec = if audio {
        selection.audio_codec.clone()
    } else {
        None
    };
    if selection.audio_codec.as_deref() == Some("opus") {
        next.audio_sample_rate = 48_000;
    }
    next.audio = audio;
    next.estimated_bytes =
        estimate_export_bytes(next.video_bitrate, next.audio_bitrate, next.duration, audio);
    next
}

/// Default filename; the extension follows the container.
#[must_use]
pub fn export_filename(project_name: &str, container: ExportContainer) -> String {
    let base: String = project_name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = base.trim_matches('-');
    let base = if trimmed.is_empty() {
        "export"
    } else {
        trimmed
    };
    let base: String = base.chars().take(80).collect();
    let extension = match container {
        ExportContainer::Mp4 => "mp4",
        ExportContainer::Webm => "webm",
        ExportContainer::Gif => "gif",
    };
    format!("{base}.{extension}")
}

/// Forces a user-provided filename to match the container.
#[must_use]
pub fn ensure_export_extension(name: &str, container: ExportContainer) -> String {
    let extension = match container {
        ExportContainer::Mp4 => ".mp4",
        ExportContainer::Webm => ".webm",
        ExportContainer::Gif => ".gif",
    };
    let known = [".mp4", ".webm", ".mov", ".mkv", ".gif"]
        .iter()
        .any(|suffix| name.to_ascii_lowercase().ends_with(suffix));
    let base = if known {
        name.rsplit_once('.').map_or(name, |(base, _)| base)
    } else {
        name
    };
    format!("{base}{extension}")
}

/// Container implied by a filename.
#[must_use]
pub fn container_from_filename(filename: &str) -> ExportContainer {
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".webm") {
        ExportContainer::Webm
    } else if lower.ends_with(".gif") {
        ExportContainer::Gif
    } else {
        ExportContainer::Mp4
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::ExportResolution;
    use ezdit_model::{Canvas, Project, ProjectId, ZoomFocus, ZoomId};

    fn project() -> Project {
        let mut project = Project::blank(ProjectId::from("test"), "My Demo");
        project.canvas = Canvas {
            width: 1920,
            height: 1080,
            fps: 60.0,
        };
        project
    }

    #[test]
    fn explicit_size_is_rounded_to_four() {
        let settings = ExportSettings {
            width: Some(1919),
            height: Some(1081),
            ..ExportSettings::default()
        };
        let size = resolve_export_size(&project(), &settings);
        assert_eq!((size.width, size.height), (1916, 1080));
    }

    #[test]
    fn one_explicit_side_derives_the_other() {
        let settings = ExportSettings {
            width: Some(1080),
            aspect: Some(ExportAspect::Vertical),
            ..ExportSettings::default()
        };
        let size = resolve_export_size(&project(), &settings);
        assert_eq!(size.width, 1080);
        assert_eq!(size.height, 1920);
    }

    #[test]
    fn vertical_preset_uses_short_then_long_side() {
        let settings = ExportSettings {
            resolution: Some(ExportResolution::P1080),
            aspect: Some(ExportAspect::Vertical),
            ..ExportSettings::default()
        };
        let size = resolve_export_size(&project(), &settings);
        assert_eq!((size.width, size.height), (1080, 1920));
    }

    #[test]
    fn frame_count_rounds_up_with_a_tolerance() {
        assert_eq!(frame_count(1.0, 60.0), 60);
        assert_eq!(frame_count(1.0 / 60.0, 60.0), 1);
        assert_eq!(frame_count(0.0, 60.0), 1);
    }

    #[test]
    fn range_is_clamped_and_empty_ranges_are_rejected() {
        let mut project = project();
        project.tracks = vec![ezdit_model::Track {
            id: ezdit_core::TrackId::from("t"),
            kind: ezdit_model::TrackKind::Video,
            name: "v".to_owned(),
            muted: false,
            locked: false,
            clips: vec![clip("c", 0.0, 2.0)],
            extra: ezdit_model::Extra::new(),
        }];
        let range = resolve_export_range(
            &project,
            Some(crate::ExportRange {
                start: Some(-5.0),
                end: Some(99.0),
            }),
        )
        .expect("valid range");
        assert!((range.start - 0.0).abs() < 1e-9);
        assert!((range.end - 2.0).abs() < 1e-9);
        let error = resolve_export_range(
            &project,
            Some(crate::ExportRange {
                start: Some(1.0),
                end: Some(1.0),
            }),
        )
        .expect_err("empty range");
        assert_eq!(error.to_string(), "The export range is empty.");
    }

    #[test]
    fn bitrate_estimate_respects_quality_and_explicit_values() {
        let high = estimate_video_bitrate(1920, 1080, 60.0, ExportQuality::High);
        let low = estimate_video_bitrate(1920, 1080, 60.0, ExportQuality::Low);
        assert!(high > low);
        assert_eq!(
            resolve_video_bitrate(Some(12_000_000), 1280, 720, 30.0, ExportQuality::Low),
            12_000_000
        );
    }

    #[test]
    fn filename_is_sanitised_and_extension_is_forced() {
        assert_eq!(
            export_filename("Demo — Ship faster", ExportContainer::Mp4),
            "Demo---Ship-faster.mp4"
        );
        assert_eq!(
            ensure_export_extension("clip.mov", ExportContainer::Webm),
            "clip.webm"
        );
    }

    #[test]
    fn auto_reframe_follows_zoom_focus() {
        let mut project = project();
        project.zooms = Some(vec![ZoomSegment {
            id: ZoomId::from("z1"),
            start: 0.0,
            end: 2.0,
            scale: 2.0,
            focus: ZoomFocus {
                mode: ezdit_model::ZoomFocusMode::Fixed,
                x: 0.25,
                y: 0.75,
            },
            spotlight: None,
            ease: None,
            effect: None,
            ramp_in: Some(0.01),
            ramp_out: Some(0.01),
            clicks: None,
            focus_width: None,
            focus_height: None,
            extra: ezdit_model::Extra::new(),
        }]);
        let frames = build_auto_reframe(
            project.zooms.as_deref(),
            2.0,
            1920.0,
            1080.0,
            9.0 / 16.0,
            10.0,
        );
        assert!(!frames.is_empty());
        let middle = frames.get(frames.len() / 2).expect("middle frame");
        assert!(middle.cx < 0.5);
    }

    #[test]
    fn gif_plan_caps_fps_size_and_drops_audio() {
        let mut project = project();
        project.tracks = vec![ezdit_model::Track {
            id: ezdit_core::TrackId::from("t"),
            kind: ezdit_model::TrackKind::Video,
            name: "v".to_owned(),
            muted: false,
            locked: false,
            clips: vec![clip("c", 0.0, 2.0)],
            extra: ezdit_model::Extra::new(),
        }];
        let settings = ExportSettings {
            width: Some(3840),
            height: Some(2160),
            fps: Some(60.0),
            format: Some(ExportFormat::Gif),
            audio: Some(true),
            ..ExportSettings::default()
        };
        let plan = plan_export(&project, &settings).expect("gif plan");
        assert_eq!(plan.container, ExportContainer::Gif);
        assert_eq!(plan.fps, GIF_MAX_FPS);
        assert_eq!((plan.width, plan.height), (1280, 720));
        assert!(!plan.audio);
        assert_eq!(cap_gif_size(320, 180), (320, 180));
        assert_eq!(container_from_filename("clip.GIF"), ExportContainer::Gif);
        assert_eq!(export_filename("Demo", ExportContainer::Gif), "Demo.gif");
        assert_eq!(
            ensure_export_extension("clip.mp4", ExportContainer::Gif),
            "clip.gif"
        );
    }

    fn clip(id: &str, start: f64, duration: f64) -> ezdit_model::Clip {
        ezdit_model::Clip {
            id: ezdit_core::ClipId::from(id),
            name: id.to_owned(),
            kind: ezdit_model::ClipKind::Screen,
            start,
            duration,
            source_in: 0.0,
            media_id: Some(ezdit_core::AssetId::from("asset")),
            transform: ezdit_model::Transform::default(),
            keyframes: ezdit_model::ClipKeyframes::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ezdit_model::ClipEffects::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: ezdit_model::Extra::new(),
        }
    }
}
