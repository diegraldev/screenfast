//! Offscreen render → NV12 → FFmpeg encoder → MP4/WebM mux.
//!
//! Export reads the same [`ezdit_scene::Scene`] as preview, iterates frames at exactly
//! `index / fps`, pipelines render/convert/readback/encode and muxes the offline audio mixdown.
//! Nothing here reads live playback state.
//!
//! The architecture is the validated spike S3 design, run as a 3-stage pipeline: a
//! decode-ahead worker thread sequentially decodes the next source frames (see
//! [`PrefetchScheduler`]) while the compositor renders RGBA into an offscreen target, two
//! compute passes write packed BT.709 NV12, and a 2-slot double-buffered staging ring keeps
//! the readback overlapped with rendering — frame `i` is rendered and copied into staging
//! slot `i % 2` *before* the previous frame is mapped, copied out and handed through a
//! bounded 3-buffer pool to the FFmpeg writer thread — and FFmpeg muxes a normal container.

#![forbid(unsafe_code)]

pub mod capabilities;
pub mod encoder;
pub mod frames;
pub mod gpu;
pub mod plan;
pub mod sink;
pub mod subtitles;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use ezdit_audio::plan::{
    AudioRange, DecodedAudio, MixdownSettings, audio_frame_count, render_mixdown_chunks,
};
use ezdit_autoedit::ReframeKeyframe;
use ezdit_autoedit::types::{CameraState, CursorPath, ZoomPlan};
use ezdit_media::{AudioBuffer, AudioDecodeOptions, FrameLease};
use ezdit_render::{
    CaptionTheme, Compositor, GpuContext, OffscreenTarget, Overlays, RenderOptions,
};
use ezdit_scene::{BuildSceneOptions, Camera, RenderCursor, SceneBuilder};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use capabilities::{
    CodecCandidateSpec, discover_vaapi_device, encoder_cache_dir, encoder_cache_path,
    gpu_fingerprint, parse_encoder_list, plan_codec_candidates, probe_capabilities,
    reset_capability_cache, select_supported_plan, select_vaapi_device,
};
pub use frames::{
    DecodeAheadWorker, ExportFrameSource, FrameRequest, PrefetchJob, PrefetchScheduler,
    collect_scene_requests, frame_request_key,
};
pub use gpu::Nv12Pipeline;
pub use plan::{
    CropBox, CropSampler, ExportPlan, ExportRangePlan, ExportSize, GIF_MAX_FPS, GIF_MAX_LONG_EDGE,
    ResolvedAudioSettings, apply_codec_selection, aspect_ratio, build_auto_reframe, cap_gif_size,
    capability_options, container_from_filename, create_crop_sampler,
    create_crop_sampler_for_aspect, create_export_reframe, ensure_export_extension,
    estimate_export_bytes, estimate_video_bitrate, export_filename, frame_count, has_audible_audio,
    normalize_fps, plan_export, resolve_audio_settings, resolve_export_range, resolve_export_size,
    resolve_video_bitrate, round_dimension,
};
pub use sink::{OutputPlan, resolve_output, sanitize_filename};
pub use subtitles::{
    SubtitleCue, format_srt_timestamp, format_vtt_timestamp, project_captions, srt_sidecar_path,
    to_srt, to_vtt, write_srt_sidecar,
};

/// Container the shell asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFormat {
    /// Prefer MP4, fall back to a container the platform supports.
    #[default]
    Auto,
    /// MP4.
    Mp4,
    /// WebM.
    Webm,
    /// Animated GIF (palette-optimised, ≤15 fps, ≤720p long edge, no audio).
    Gif,
}

/// The container actually written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportContainer {
    /// MP4.
    Mp4,
    /// WebM.
    Webm,
    /// Animated GIF.
    Gif,
}

/// Output shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportAspect {
    /// Keep the project canvas aspect.
    #[default]
    Source,
    /// 16:9.
    #[serde(rename = "16:9")]
    Wide,
    /// 9:16.
    #[serde(rename = "9:16")]
    Vertical,
    /// 1:1.
    #[serde(rename = "1:1")]
    Square,
}

/// Named delivery resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportResolution {
    /// 1280×720.
    #[serde(rename = "720p")]
    P720,
    /// 1920×1080.
    #[serde(rename = "1080p")]
    P1080,
    /// 3840×2160.
    #[serde(rename = "4k")]
    P4k,
}

impl ExportResolution {
    /// Returns the short side and long side in pixels.
    #[must_use]
    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::P720 => (720, 1280),
            Self::P1080 => (1080, 1920),
            Self::P4k => (2160, 3840),
        }
    }
}

/// Delivery quality preset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportQuality {
    /// Low bitrate.
    Low,
    /// Medium bitrate.
    Medium,
    /// High bitrate.
    #[default]
    High,
    /// Very high bitrate.
    #[serde(rename = "very-high")]
    VeryHigh,
    /// Draft alias.
    Draft,
    /// Balanced alias.
    Balanced,
    /// Best alias.
    Best,
}

/// Hardware encoder preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportHardwarePreference {
    /// Let the encoder choose.
    #[default]
    Auto,
    /// Require hardware.
    PreferHardware,
    /// Require software.
    PreferSoftware,
    /// No preference.
    NoPreference,
}

/// Time range on the project timeline in seconds.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRange {
    pub start: Option<f64>,
    pub end: Option<f64>,
}

/// Audio encoder settings.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportAudioSettings {
    pub bitrate: Option<u64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub master_volume: Option<f64>,
    pub chunk_seconds: Option<f64>,
    pub decode_seconds: Option<f64>,
}

impl Default for ExportAudioSettings {
    fn default() -> Self {
        Self {
            bitrate: Some(192_000),
            sample_rate: Some(48_000),
            channels: Some(2),
            master_volume: None,
            chunk_seconds: None,
            decode_seconds: None,
        }
    }
}

/// The shell's export settings.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSettings {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub resolution: Option<ExportResolution>,
    pub fps: Option<f64>,
    pub bitrate: Option<u64>,
    pub format: Option<ExportFormat>,
    pub aspect: Option<ExportAspect>,
    pub range: Option<ExportRange>,
    pub audio: Option<bool>,
    pub audio_settings: Option<ExportAudioSettings>,
    pub quality: Option<ExportQuality>,
    pub key_frame_interval: Option<f64>,
    pub prefetch_frames: Option<usize>,
    pub hardware_acceleration: Option<ExportHardwarePreference>,
    pub reframe: Option<ReframeChoice>,
    pub target: Option<ExportTarget>,
    pub filename: Option<String>,
    /// Legacy sidecar toggle, kept for settings compatibility and now
    /// ignored: captions are rendered into the exported frames, and
    /// `export_project` never writes a `<stem>.srt` sidecar next to the
    /// video (see [`ExportResult::subtitle_path`]).
    pub export_captions: Option<bool>,
}

/// Reframe choice: centre crop, auto zoom, or explicit keyframes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ReframeChoice {
    /// `center` or `auto`.
    Mode(String),
    /// Explicit keyframes.
    Keyframes(Vec<ReframeKeyframe>),
}

/// Where the encoded bytes go.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExportTarget {
    /// Prefer the bundle scratch folder, fall back to the system temp directory.
    Auto,
    /// A scratch file in the system temp directory (native export always names a file).
    Memory,
    /// Bundle cache folder.
    Bundle {
        /// Optional file name.
        filename: Option<String>,
        /// Keep the scratch file after export.
        keep_file: bool,
    },
    /// A path chosen by the user.
    File {
        /// Destination path.
        path: PathBuf,
    },
}

/// The media-engine seam export needs.
pub trait ExportMedia: Send + Sync {
    /// Returns a decoded frame at a source time.
    fn frame_lease(
        &self,
        asset: &ezdit_core::AssetId,
        source_time: f64,
    ) -> Result<FrameLease, ezdit_media::MediaError>;

    /// Decodes an audio range.
    fn decode_audio(
        &self,
        asset: &ezdit_core::AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<AudioBuffer, ezdit_media::MediaError>;

    /// Warms frames ahead of the encoder.
    fn prefetch(
        &self,
        asset: &ezdit_core::AssetId,
        from: f64,
        frames: usize,
    ) -> Result<(), ezdit_media::MediaError>;
}

/// A cooperative cancellation flag shared with the UI.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Creates an uncancelled token.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Returns true once cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Clears the flag so the token can be reused.
    pub fn reset(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Everything one export call needs.
pub struct ExportOptions<'a> {
    /// Settings from the dialog.
    pub settings: ExportSettings,
    /// Media provider.
    pub media: &'a dyn ExportMedia,
    /// Optional webcam alpha masks.
    pub matte_source: Option<&'a dyn ezdit_scene::MatteSource>,
    /// Optional synthetic cursor, either fixed or sampled per output frame.
    pub cursor: Option<CursorProvider<'a>>,
    /// Optional cancellation flag.
    pub cancel: Option<&'a CancelToken>,
    /// Directory for temporary files; defaults to the system temp directory.
    pub scratch_dir: Option<&'a Path>,
}

/// Cursor source for export.
pub enum CursorProvider<'a> {
    /// One prebuilt cursor reused for every frame.
    Fixed(&'a RenderCursor),
    /// Called once per timeline time.
    Sampled(&'a dyn Fn(f64) -> Option<RenderCursor>),
}

/// Export phases reported to the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportPhase {
    /// Probing codecs and preparing the sink.
    Preparing,
    /// Decoding and mixing audio.
    Audio,
    /// Rendering and encoding video.
    Video,
    /// Muxing and moving the file into place.
    Finalizing,
    /// Finished.
    Done,
}

/// Progress for the export dialog.
///
/// `percent` is the *whole-export* fraction (see [`overall_percent`]), so the
/// bar moves a little during audio preparation and finalising instead of
/// sitting at 0% and then jumping. `fps`/`eta_seconds` describe the video
/// stage rate measured from that stage's own start (probe/audio time does
/// not drag the rate down anymore).
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgress {
    pub phase: Option<ExportPhase>,
    pub frame: u64,
    pub frames: u64,
    pub percent: f64,
    pub elapsed_ms: u64,
    pub fps: f64,
    pub eta_seconds: Option<f64>,
    pub encoded_bytes: u64,
    pub audio_frames: u64,
    pub audio_total_frames: u64,
    pub width: u32,
    pub height: u32,
}

/// Callbacks the UI installs for an export.
#[derive(Default)]
pub struct ExportCallbacks<'a> {
    /// Progress updates.
    pub on_progress: Option<&'a dyn Fn(&ExportProgress)>,
    /// Phase changes.
    pub on_phase: Option<&'a dyn Fn(ExportPhase)>,
    /// Non-fatal warnings.
    pub on_warning: Option<&'a dyn Fn(&str)>,
}

/// Where time went during export.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportTimings {
    pub total_ms: u64,
    pub render_ms: u64,
    pub decode_wait_ms: u64,
    pub encode_wait_ms: u64,
    pub audio_ms: u64,
    pub finalize_ms: u64,
    /// Encoder probing time (near-zero on a capability-cache hit).
    #[serde(default)]
    pub probe_ms: u64,
    /// Offscreen GPU init time (near-zero when the cached context is reused).
    #[serde(default)]
    pub gpu_init_ms: u64,
}

/// The finished file.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub path: PathBuf,
    pub filename: String,
    pub mime_type: String,
    pub container: ExportContainer,
    pub codec: String,
    pub audio_codec: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub frames: u64,
    pub duration_seconds: f64,
    pub bytes: u64,
    pub milliseconds: u64,
    pub timings: ExportTimings,
    pub warnings: Vec<String>,
    /// True when the file lives in a scratch directory and may be deleted by [`Self::cleanup`].
    pub temporary: bool,
    /// Path of a `.srt` sidecar from older exports. Always `None` now:
    /// captions are burned into the video frames and no sidecar file is
    /// written alongside the export. Kept so existing results keep
    /// deserialising.
    #[serde(default)]
    pub subtitle_path: Option<PathBuf>,
}

impl ExportResult {
    /// Deletes the file when it is a scratch file. Safe to call more than once.
    pub fn cleanup(&self) -> Result<(), ExportError> {
        if !self.temporary {
            return Ok(());
        }
        sink::remove_quiet(&self.path);
        Ok(())
    }
}

/// One encoder candidate the platform accepted.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbedCodecPlan {
    pub container: ExportContainer,
    pub video_codec: String,
    /// FFmpeg encoder name that accepted the configuration.
    pub encoder: String,
    pub audio_codec: Option<String>,
    pub label: String,
    pub video_supported: bool,
    pub audio_supported: bool,
    pub hardware_acceleration: String,
}

/// Codec capabilities for the export dialog.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportCapabilities {
    pub available: bool,
    pub chosen: Option<ProbedCodecPlan>,
    pub candidates: Vec<ProbedCodecPlan>,
    pub notes: Vec<String>,
    /// Ordered encoders to retry with when the chosen one fails to spawn or encode
    /// (same codec's remaining encoders first, then later candidates, down to software).
    #[serde(default)]
    pub fallbacks: Vec<ProbedCodecPlan>,
}

/// Options for capability probing.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityOptions {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub bitrate: Option<u64>,
    pub format: Option<ExportFormat>,
    pub quality: Option<ExportQuality>,
    pub hardware_acceleration: Option<ExportHardwarePreference>,
    pub audio: Option<bool>,
    pub audio_bitrate: Option<u64>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u16>,
    pub key_frame_interval: Option<f64>,
    /// Probe every candidate instead of stopping at the first verified one.
    /// `None`/`Some(false)` = lazy (export path); the dialog probe passes `Some(true)`
    /// so every codec tile can be lit up from one scan.
    #[serde(default)]
    pub full_probe: Option<bool>,
}

/// Export errors.
#[derive(Debug, Error)]
pub enum ExportError {
    /// No encoder can satisfy the requested settings.
    #[error("No video encoder can produce this export; choose 1080p H.264 and try again.")]
    NoEncoder,

    /// The requested format is not supported by this build.
    #[error("This export cannot be encoded: {message}")]
    Unsupported {
        /// Actionable reason.
        message: String,
    },

    /// The export range is empty.
    #[error("The export range is empty.")]
    InvalidRange,

    /// The export frame rate is invalid.
    #[error("The export frame rate must be positive.")]
    InvalidFps,

    /// The GPU pipeline could not be prepared.
    #[error("The export renderer could not start: {message}")]
    Setup {
        /// Underlying reason.
        message: String,
    },

    /// A source frame could not be decoded.
    #[error(
        "Could not decode the first export frame. This build may not support the source video codec."
    )]
    Decode,

    /// Encoding failed.
    #[error("Encoding failed at frame {frame}: {message}")]
    Encode {
        /// Output frame index.
        frame: u64,
        /// Underlying reason.
        message: String,
    },

    /// The output file could not be written.
    #[error("Could not write {path}: {message}")]
    Write {
        /// Destination path.
        path: String,
        /// Underlying reason.
        message: String,
    },

    /// Cancelled by the user.
    #[error("Export cancelled.")]
    Cancelled,

    /// A scratch file could not be removed.
    #[error("The temporary export file {path} could not be removed.")]
    Cleanup {
        /// Path involved.
        path: String,
    },
}

impl ExportError {
    fn render(error: ezdit_render::RenderError) -> Self {
        Self::Setup {
            message: error.to_string(),
        }
    }
}

fn is_cancelled(options: &ExportOptions<'_>) -> bool {
    options.cancel.is_some_and(CancelToken::is_cancelled)
}

fn check_cancel(options: &ExportOptions<'_>) -> Result<(), ExportError> {
    if is_cancelled(options) {
        Err(ExportError::Cancelled)
    } else {
        Ok(())
    }
}

fn unique_warnings<'a>(callbacks: &'a ExportCallbacks<'_>) -> impl FnMut(&str) + 'a {
    let mut seen = std::collections::HashSet::new();
    move |message: &str| {
        if seen.insert(message.to_owned()) {
            tracing::warn!(%message, "export warning");
            if let Some(on_warning) = callbacks.on_warning {
                on_warning(message);
            }
        }
    }
}

/// Cached offscreen GPU resources, reused across exports in one process.
///
/// Creating the adapter/device and compiling the compositor's shader pipelines costs
/// ~2.8 s; consecutive exports (e.g. "Export another") should not pay it again. The
/// target + NV12 pipeline are keyed by size because the pipeline's bind groups are
/// created against one target view; the context + compositor are size-independent
/// (the compositor is simply resized).
struct CachedExportGpu {
    context: GpuContext,
    compositor: Compositor,
    target: Option<OffscreenTarget>,
    pipeline: Option<Nv12Pipeline>,
}

fn export_gpu_cache() -> &'static std::sync::Mutex<Option<CachedExportGpu>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CachedExportGpu>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

/// Drops the cached offscreen GPU context. Tests call this between scenarios.
pub fn reset_export_gpu_cache() {
    if let Ok(mut slot) = export_gpu_cache().lock() {
        *slot = None;
    }
}

/// RAII handle to a [`CachedExportGpu`]: taken out of the cache on acquire and put
/// back on drop (unless marked discarded after a GPU-side failure), so every exit
/// path of `export_project` restores it without manual bookkeeping.
struct ExportGpuGuard {
    entry: Option<CachedExportGpu>,
    discard: bool,
}

impl ExportGpuGuard {
    fn acquire(width: u32, height: u32) -> Result<Self, ExportError> {
        let entry = match export_gpu_cache().lock() {
            Ok(mut slot) => slot.take(),
            Err(_) => None,
        };
        let entry = match entry {
            Some(entry) => entry,
            None => {
                let context = GpuContext::new().map_err(ExportError::render)?;
                let (device, queue) = context.parts();
                CachedExportGpu {
                    context,
                    compositor: Compositor::new(device, queue),
                    target: None,
                    pipeline: None,
                }
            }
        };
        let mut guard = Self {
            entry: Some(entry),
            discard: false,
        };
        let entry = guard.entry.as_mut().ok_or_else(|| ExportError::Setup {
            message: "The export GPU cache was empty.".to_owned(),
        })?;
        entry
            .compositor
            .resize(width, height)
            .map_err(ExportError::render)?;
        let sized = entry
            .target
            .as_ref()
            .is_some_and(|target| target.width == width && target.height == height)
            && entry
                .pipeline
                .as_ref()
                .is_some_and(|pipeline| pipeline.size() == (width, height));
        if !sized {
            entry.target = None;
            entry.pipeline = None;
            let (device, queue) = entry.context.parts();
            let target =
                OffscreenTarget::new(&device, width, height, wgpu::TextureFormat::Rgba8Unorm)
                    .map_err(ExportError::render)?;
            let pipeline = Nv12Pipeline::new(&device, &queue, &target.view, width, height)?;
            entry.pipeline = Some(pipeline);
            entry.target = Some(target);
        }
        Ok(guard)
    }
}

impl Drop for ExportGpuGuard {
    fn drop(&mut self) {
        if self.discard {
            return;
        }
        let Some(mut entry) = self.entry.take() else {
            return;
        };
        if let Some(pipeline) = entry.pipeline.as_mut() {
            pipeline.reset();
        }
        if let Ok(mut slot) = export_gpu_cache().lock()
            && slot.is_none()
        {
            *slot = Some(entry);
        }
    }
}

/// Runs a complete export.
pub fn export_project(
    project: &ezdit_model::Project,
    options: &ExportOptions<'_>,
    callbacks: &ExportCallbacks<'_>,
) -> Result<ExportResult, ExportError> {
    let started = Instant::now();
    let mut warn = unique_warnings(callbacks);
    check_cancel(options)?;

    let base_plan = plan_export(project, &options.settings)?;
    let mut timings = ExportTimings::default();
    let mut warnings: Vec<String> = Vec::new();
    let probe_started = Instant::now();
    let capabilities = probe_capabilities(&capability_options(&base_plan, &options.settings));
    timings.probe_ms = millis(probe_started);
    tracing::info!(probe_ms = timings.probe_ms, "export encoder probe finished");
    // A cancel that landed during the probe must not pay for an audio mixdown
    // or a full GPU pipeline initialisation.
    check_cancel(options)?;
    let Some(selection) = capabilities.chosen.clone() else {
        return Err(capabilities::unsupported_error(&capabilities));
    };
    let mut plan = apply_codec_selection(&base_plan, &selection);
    if plan.video_codec.is_none() {
        return Err(ExportError::NoEncoder);
    }
    // Attempt chain: the probed encoder first, then every fallback candidate down to
    // software. A spawn/first-frame/encode failure retries with the next candidate
    // instead of hard-failing the export.
    let chain: Vec<ProbedCodecPlan> = std::iter::once(selection)
        .chain(capabilities.fallbacks.iter().cloned())
        .collect();
    let audio_settings = resolve_audio_settings(&options.settings);

    let filename = options.settings.filename.as_deref().map_or_else(
        || export_filename(&project.name, plan.container),
        |name| ensure_export_extension(name, plan.container),
    );
    let output = resolve_output(
        options.settings.target.as_ref(),
        &filename,
        options.scratch_dir,
    )?;
    let final_path = output.path.clone();
    let part = sink::part_path(&final_path);

    if let Some(on_phase) = callbacks.on_phase {
        on_phase(ExportPhase::Preparing);
    }
    emit_progress(
        &plan,
        ExportPhase::Preparing,
        0,
        started,
        started,
        0,
        0,
        0,
        callbacks,
    );

    let mut audio_frames = 0_u64;
    let audio_total_frames = if plan.audio {
        audio_frame_count(plan.duration, f64::from(plan.audio_sample_rate))
    } else {
        0
    };

    // 1. Audio mixdown to a raw f32 scratch file. Streaming keeps memory bounded.
    let audio_path = if plan.audio {
        if let Some(on_phase) = callbacks.on_phase {
            on_phase(ExportPhase::Audio);
        }
        let directory = final_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(std::env::temp_dir, Path::to_path_buf);
        let path = sink::temporary_path(&directory, "ezdit-audio", "pcm");
        let audio_started = Instant::now();
        match render_audio_file(
            project,
            options,
            &plan,
            &audio_settings,
            &path,
            &mut warn,
            callbacks,
            started,
        ) {
            Ok(frames) => {
                audio_frames = frames;
                timings.audio_ms = millis(audio_started);
                Some(path)
            }
            Err(error) => {
                sink::remove_quiet(&path);
                return Err(error);
            }
        }
    } else {
        None
    };

    // 2. GPU pipeline (cached across exports) and the encoder attempt loop.
    if let Err(error) = check_cancel(options) {
        if let Some(path) = audio_path.as_ref() {
            sink::remove_quiet(path);
        }
        return Err(error);
    }
    if let Some(on_phase) = callbacks.on_phase {
        on_phase(ExportPhase::Video);
    }
    let gpu_init_started = Instant::now();
    let mut guard = match ExportGpuGuard::acquire(plan.width, plan.height) {
        Ok(guard) => guard,
        Err(error) => {
            if let Some(path) = audio_path.as_ref() {
                sink::remove_quiet(path);
            }
            return Err(error);
        }
    };
    timings.gpu_init_ms = millis(gpu_init_started);
    tracing::info!(
        probe_ms = timings.probe_ms,
        gpu_init_ms = timings.gpu_init_ms,
        "export startup ready"
    );
    let mut builder = SceneBuilder::new(project.canvas.width.max(1), project.canvas.height.max(1));
    let mut source = ExportFrameSource::new(options.media);
    let Some(cached) = guard.entry.as_mut() else {
        if let Some(path) = audio_path.as_ref() {
            sink::remove_quiet(path);
        }
        return Err(ExportError::Setup {
            message: "The export GPU cache was empty.".to_owned(),
        });
    };
    let CachedExportGpu {
        compositor,
        target,
        pipeline,
        ..
    } = cached;
    let (Some(render_target), Some(pipeline)) = (target.as_ref(), pipeline.as_mut()) else {
        if let Some(path) = audio_path.as_ref() {
            sink::remove_quiet(path);
        }
        return Err(ExportError::Setup {
            message: "The export GPU pipeline was not prepared.".to_owned(),
        });
    };

    let mut last_error: Option<ExportError> = None;
    let mut discard_gpu = false;
    let mut succeeded = false;
    for (attempt, attempt_selection) in chain.iter().enumerate() {
        if let Err(error) = check_cancel(options) {
            last_error = Some(error);
            break;
        }
        let mut attempt_plan = apply_codec_selection(&base_plan, attempt_selection);
        // The mixdown scratch file was rendered at the chosen plan's sample rate;
        // keep declaring that rate for fallback containers (ffmpeg resamples).
        attempt_plan.audio_sample_rate = plan.audio_sample_rate;
        let audio_track = audio_path.as_ref().map(|path| encoder::AudioTrack {
            path,
            sample_rate: attempt_plan.audio_sample_rate,
            channels: attempt_plan.audio_channels,
            bitrate: attempt_plan.audio_bitrate,
        });
        let encoder = match encoder::VideoEncoder::spawn(
            attempt_selection,
            &attempt_plan,
            audio_track.as_ref(),
            &part,
            plan::resolve_key_frame_interval(&options.settings, &attempt_plan),
        ) {
            Ok(encoder) => encoder,
            Err(error) => {
                let next = chain
                    .get(attempt + 1)
                    .map_or("none", |plan| plan.encoder.as_str());
                let message = format!(
                    "Encoder {} could not start ({error}); trying {next}.",
                    attempt_selection.encoder
                );
                warn(&message);
                warnings.push(message);
                last_error = Some(error);
                sink::remove_quiet(&part);
                continue;
            }
        };
        let render_result = render_video(
            project,
            options,
            &attempt_plan,
            compositor,
            &mut builder,
            &mut source,
            pipeline,
            render_target,
            &encoder,
            &part,
            started,
            &mut warn,
            callbacks,
            &mut timings,
            &mut warnings,
        );
        if let Err(error) = render_result {
            encoder.abort();
            source.clear();
            sink::remove_quiet(&part);
            if matches!(error, ExportError::Setup { .. }) {
                discard_gpu = true;
            }
            let retryable = matches!(error, ExportError::Encode { .. });
            let detail = error.to_string();
            last_error = Some(error);
            if retryable && attempt + 1 < chain.len() {
                let next = chain[attempt + 1].encoder.clone();
                let message = format!(
                    "Encoder {} failed ({detail}); trying {next}.",
                    attempt_selection.encoder
                );
                warn(&message);
                warnings.push(message);
                pipeline.reset();
                continue;
            }
            break;
        }
        if let Err(error) = check_cancel(options) {
            encoder.abort();
            sink::remove_quiet(&part);
            last_error = Some(error);
            break;
        }
        let finish_started = Instant::now();
        let finish_result = encoder.finish();
        timings.encode_wait_ms = timings
            .encode_wait_ms
            .saturating_add(millis(finish_started));
        match finish_result {
            Ok(()) => {
                plan = attempt_plan;
                succeeded = true;
                break;
            }
            Err(error) => {
                sink::remove_quiet(&part);
                let detail = error.to_string();
                last_error = Some(error);
                if attempt + 1 < chain.len() {
                    let next = chain[attempt + 1].encoder.clone();
                    let message = format!(
                        "Encoder {} failed ({detail}); trying {next}.",
                        attempt_selection.encoder
                    );
                    warn(&message);
                    warnings.push(message);
                    pipeline.reset();
                    continue;
                }
                break;
            }
        }
    }

    if !succeeded {
        if discard_gpu {
            guard.discard = true;
        }
        if let Some(path) = audio_path.as_ref() {
            sink::remove_quiet(path);
        }
        return Err(last_error.unwrap_or(ExportError::NoEncoder));
    }

    if let Some(on_phase) = callbacks.on_phase {
        on_phase(ExportPhase::Finalizing);
    }
    emit_progress(
        &plan,
        ExportPhase::Finalizing,
        plan.frames,
        started,
        started,
        audio_frames,
        audio_total_frames,
        0,
        callbacks,
    );
    let finalize_started = Instant::now();
    if let Err(error) = sink::atomic_replace(&part, &final_path) {
        sink::remove_quiet(&part);
        if let Some(path) = audio_path.as_ref() {
            sink::remove_quiet(path);
        }
        return Err(error);
    }
    if let Some(path) = audio_path.as_ref() {
        sink::remove_quiet(path);
    }
    timings.finalize_ms = millis(finalize_started);
    timings.total_ms = millis(started);

    // No `.srt` sidecar: captions are rendered visually into the exported
    // frames, so `export_project` never writes a subtitle file next to the
    // video — whatever `export_captions` was set to. The pure SRT/WebVTT
    // helpers in `subtitles` remain for explicit caption exports.

    let bytes = std::fs::metadata(&final_path).map_or(0, |metadata| metadata.len());
    let finished_frames = plan.frames;
    let result = ExportResult {
        path: final_path.clone(),
        filename: final_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&filename)
            .to_owned(),
        mime_type: mime_type(plan.container).to_owned(),
        container: plan.container,
        codec: plan.video_codec.clone().unwrap_or_default(),
        audio_codec: plan.audio_codec.clone(),
        width: plan.width,
        height: plan.height,
        fps: plan.fps,
        frames: finished_frames,
        duration_seconds: finished_frames as f64 * plan.frame_duration,
        bytes,
        milliseconds: timings.total_ms,
        timings,
        warnings,
        temporary: output.temporary,
        subtitle_path: None,
    };
    emit_progress(
        &plan,
        ExportPhase::Done,
        plan.frames,
        started,
        started,
        audio_frames,
        audio_total_frames,
        bytes,
        callbacks,
    );
    if let Some(on_phase) = callbacks.on_phase {
        on_phase(ExportPhase::Done);
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn render_video(
    project: &ezdit_model::Project,
    options: &ExportOptions<'_>,
    plan: &ExportPlan,
    compositor: &mut Compositor,
    builder: &mut SceneBuilder,
    source: &mut ExportFrameSource<'_>,
    pipeline: &mut Nv12Pipeline,
    target: &OffscreenTarget,
    encoder: &encoder::VideoEncoder,
    part_path: &Path,
    started: Instant,
    warn: &mut impl FnMut(&str),
    callbacks: &ExportCallbacks<'_>,
    timings: &mut ExportTimings,
    warnings: &mut Vec<String>,
) -> Result<(), ExportError> {
    // Stage 1 of the export pipeline: a scoped decode-ahead worker decodes
    // future frames on its own thread while this thread renders and the
    // encoder writer thread drains NV12 frames. The scope joins the worker
    // on every exit path (success, error, cancel) before returning.
    std::thread::scope(|scope| {
        let (ahead, jobs) = DecodeAheadWorker::channel();
        let completed = ahead.completion_counter();
        let media: &dyn ExportMedia = options.media;
        scope.spawn(move || DecodeAheadWorker::run_worker(jobs, media, &completed));
        render_video_inner(
            project, options, plan, compositor, builder, source, pipeline, target, encoder,
            part_path, started, warn, callbacks, timings, warnings, &ahead,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn render_video_inner(
    project: &ezdit_model::Project,
    options: &ExportOptions<'_>,
    plan: &ExportPlan,
    compositor: &mut Compositor,
    builder: &mut SceneBuilder,
    source: &mut ExportFrameSource<'_>,
    pipeline: &mut Nv12Pipeline,
    target: &OffscreenTarget,
    encoder: &encoder::VideoEncoder,
    part_path: &Path,
    started: Instant,
    warn: &mut impl FnMut(&str),
    callbacks: &ExportCallbacks<'_>,
    timings: &mut ExportTimings,
    warnings: &mut Vec<String>,
    ahead: &DecodeAheadWorker,
) -> Result<(), ExportError> {
    let canvas_width = f64::from(project.canvas.width.max(1));
    let canvas_height = f64::from(project.canvas.height.max(1));
    let zoom_plan = ZoomPlan {
        default_effect: project.zoom_effect(),
        segments: project.zooms.clone().unwrap_or_default(),
        keyframes: Vec::new(),
        duration: project.duration(),
        cursor: CursorPath::default(),
    };
    let mut camera_state = CameraState::default();
    let mut crop = create_crop_sampler_for_aspect(project, plan.aspect, plan.reframe.as_deref());
    let frame_bytes = pipeline.frame_bytes();
    let mut pool: Vec<Vec<u8>> = Vec::new();
    let mut pending: VecDeque<(usize, u64)> = VecDeque::new();
    let mut frames_written = 0_u64;
    let mut last_progress = 0_u64;
    let mut last_percent = 0.0_f64;
    // fps/ETA are measured from the video stage's own start (see emit_progress).
    let video_started = Instant::now();
    let lookahead = options.settings.prefetch_frames.unwrap_or(4).clamp(1, 8);
    let mut scheduler = PrefetchScheduler::new(lookahead);

    for index in 0..plan.frames {
        check_cancel(options)?;
        #[allow(clippy::cast_precision_loss)]
        let frame_time = plan.start + index as f64 * plan.frame_duration;
        let crop_box = crop.sample(frame_time);
        let scale = f64::from(plan.width) / crop_box.width.max(1.0);
        let viewport = ezdit_core::Viewport {
            offset_x: -crop_box.x * scale,
            offset_y: -crop_box.y * scale,
            scale,
        };

        ezdit_autoedit::camera_at(&zoom_plan, frame_time, &mut camera_state);
        let zoomed = camera_state.scale > 1.0001;
        let camera = zoomed.then_some(Camera {
            scale: camera_state.scale,
            center_x: camera_state.cx * canvas_width,
            center_y: camera_state.cy * canvas_height,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_scale: 0.0,
            tilt_x: camera_state.tilt_x,
            tilt_y: camera_state.tilt_y,
            perspective: camera_state.perspective,
            tilt_z: camera_state.tilt_z,
            window_offset_x: camera_state.window_offset_x,
            window_offset_y: camera_state.window_offset_y,
            window_lift: camera_state.window_lift,
            shadow_offset_x: camera_state.shadow_offset_x,
            shadow_offset_y: camera_state.shadow_offset_y,
            shadow_lift: camera_state.shadow_lift,
            bg_offset_x: camera_state.bg_offset_x,
            bg_offset_y: camera_state.bg_offset_y,
            bg_scale: camera_state.bg_scale,
            bg_blur_boost: camera_state.bg_blur_boost,
            lens_distortion: camera_state.lens_distortion,
            lens_vignette: camera_state.lens_vignette,
        });
        let spotlight =
            (camera_state.spotlight.intensity > 0.0).then_some(ezdit_scene::ZoomSpotlightSample {
                intensity: camera_state.spotlight.intensity,
                radius: camera_state.spotlight.radius,
                feather: camera_state.spotlight.feather,
            });
        let build_options = BuildSceneOptions {
            camera,
            use_keyframe_camera: !zoomed,
            spotlight,
        };
        let build_started = Instant::now();
        let scene = builder.build(project, frame_time, &build_options);
        timings.render_ms = timings.render_ms.saturating_add(millis(build_started));

        let decode_started = Instant::now();
        let prime = source.prime(scene);
        timings.decode_wait_ms = timings
            .decode_wait_ms
            .saturating_add(millis(decode_started));
        // Hand the next sequential frames to the decode-ahead worker before
        // rendering, so decoding overlaps this frame's GPU work. A prime that
        // actually decoded (slow_decodes — a cache hit is microseconds and a
        // whole-prime wall clock also counts lock waits, which used to
        // re-anchor on hits and seek the decoder backwards) repositioned the
        // shared decoder to this frame, so first let queued batches settle
        // and re-anchor the scheduler at the known position.
        if index + 1 < plan.frames {
            let primed_miss = prime.slow_decodes > 0;
            if primed_miss {
                ahead.wait_idle();
            }
            let mut seen_assets: Vec<ezdit_core::AssetId> = Vec::new();
            for request in collect_scene_requests(scene) {
                if seen_assets.contains(&request.asset_id) {
                    continue;
                }
                seen_assets.push(request.asset_id.clone());
                let Some((lease_ts, lease_duration)) =
                    source.frame_span(&request.asset_id, request.source_time)
                else {
                    continue;
                };
                if primed_miss {
                    scheduler.reset(
                        &request.asset_id,
                        lease_ts,
                        lease_duration,
                        request.source_time,
                        plan.frame_duration,
                    );
                }
                if let Some(job) = scheduler.observe(
                    &request.asset_id,
                    lease_ts,
                    lease_duration,
                    request.source_time,
                    plan.frame_duration,
                ) && !ahead.submit(&job)
                {
                    // Queue full: the batch was never handed over, so rewind
                    // the cursor and re-emit it next frame instead of
                    // skipping frames the decoder never decoded ahead.
                    scheduler.rewind(&job);
                }
            }
        }
        if index == 0 && prime.requests > 0 && prime.missing == prime.requests {
            return Err(ExportError::Decode);
        }
        for warning in source.warnings() {
            warn(warning);
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }

        let overlays = Overlays {
            captions: &project.captions,
            caption_theme: CaptionTheme::default(),
            keystrokes: project.keystrokes.as_deref().unwrap_or(&[]),
            keystroke_style: project.keystroke_style.as_ref(),
            blurs: project.blurs.as_deref().unwrap_or(&[]),
            canvas_width,
            canvas_height,
        };
        let cursor = match options.cursor.as_ref() {
            Some(CursorProvider::Fixed(cursor)) => Some((*cursor).clone()),
            Some(CursorProvider::Sampled(sample)) => sample(frame_time),
            None => None,
        };
        let render_options = RenderOptions {
            viewport: Some(viewport),
            cursor: cursor.as_ref(),
            captions: true,
            caption_scale: 1.0,
            keystrokes: true,
            keystroke_scale: 1.0,
            matte_source: options.matte_source,
            overlays: Some(&overlays),
            fps: plan.fps,
        };

        let render_started = Instant::now();
        compositor
            .render(scene, source, &render_options, &target.render_target())
            .map_err(ExportError::render)?;
        timings.render_ms = timings.render_ms.saturating_add(millis(render_started));

        // Double-buffered handoff: if both staging slots are still in flight,
        // the oldest finished frame is drained (and piped to FFmpeg) first,
        // freeing its slot. This frame's conversion is then submitted into the
        // free slot *before* any completed frame is read below, so the GPU
        // convert for frame `i` runs while the CPU copies frame `i - 1` out
        // and hands it to the encoder. Queue ordering makes this safe even
        // though every frame renders into the same offscreen target: the
        // convert for `i` was queued before the render pass for `i + 1`.
        if pipeline.free_slot().is_none() {
            let encode_started = Instant::now();
            drain_pending(
                pipeline,
                &mut pending,
                encoder,
                &mut pool,
                &mut frames_written,
                frame_bytes,
                true,
            )?;
            timings.encode_wait_ms = timings
                .encode_wait_ms
                .saturating_add(millis(encode_started));
        }
        let Some(slot) = pipeline.free_slot() else {
            return Err(ExportError::Setup {
                message: "The GPU readback pipeline is full.".to_owned(),
            });
        };
        pipeline.submit(slot, &target.view)?;
        pending.push_back((slot, index));

        // Now read back whichever finished frames are ready — the front of the
        // queue (frame `i - 1` in steady state), never blocking on frame `i`
        // itself, whose conversion is still in flight on the GPU.
        pipeline.poll()?;
        let encode_started = Instant::now();
        drain_pending(
            pipeline,
            &mut pending,
            encoder,
            &mut pool,
            &mut frames_written,
            frame_bytes,
            false,
        )?;
        timings.encode_wait_ms = timings
            .encode_wait_ms
            .saturating_add(millis(encode_started));

        let elapsed = millis(started);
        let percent = overall_percent(ExportPhase::Video, index + 1, plan.frames, 0, 0);
        let force = index + 1 == plan.frames || index == 0;
        if progress_due(
            force,
            elapsed.saturating_sub(last_progress),
            last_percent,
            percent,
        ) {
            last_progress = elapsed;
            last_percent = percent;
            let bytes = std::fs::metadata(part_path).map_or(0, |metadata| metadata.len());
            emit_progress(
                plan,
                ExportPhase::Video,
                index + 1,
                started,
                video_started,
                0,
                0,
                bytes,
                callbacks,
            );
        }
    }

    // 3. Drain every in-flight readback (flushing the final double-buffer slot)
    //    before closing the encoder.
    loop {
        pipeline.wait_idle()?;
        if drain_pending(
            pipeline,
            &mut pending,
            encoder,
            &mut pool,
            &mut frames_written,
            frame_bytes,
            true,
        )? == 0
            && pending.is_empty()
        {
            break;
        }
    }
    if frames_written != plan.frames {
        return Err(ExportError::Encode {
            frame: frames_written,
            message: "The encoder did not receive every frame.".to_owned(),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn drain_pending(
    pipeline: &mut Nv12Pipeline,
    pending: &mut VecDeque<(usize, u64)>,
    encoder: &encoder::VideoEncoder,
    pool: &mut Vec<Vec<u8>>,
    frames_written: &mut u64,
    frame_bytes: usize,
    force: bool,
) -> Result<usize, ExportError> {
    let mut written = 0;
    while let Some(&(slot, frame_index)) = pending.front() {
        if !pipeline.is_ready(slot) {
            if !force {
                break;
            }
            // Wait for this slot's own submission only; the map callback
            // fires during the wait, and a poll afterwards collects it even
            // on drivers that complete the submission just ahead of it.
            pipeline.wait_slot(slot)?;
            pipeline.poll()?;
            if !pipeline.is_ready(slot) {
                return Err(ExportError::Setup {
                    message: "The GPU frame never finished mapping.".to_owned(),
                });
            }
        }
        if pipeline.failed(slot) {
            return Err(ExportError::Setup {
                message: "The GPU frame mapping failed.".to_owned(),
            });
        }
        let mut buffer = pool
            .pop()
            .or_else(|| encoder.try_recv_recycle())
            .unwrap_or_else(|| vec![0_u8; frame_bytes]);
        pipeline.write_frame(slot, &mut buffer)?;
        encoder.send(buffer, frame_index)?;
        pending.pop_front();
        *frames_written = frames_written.saturating_add(1);
        written += 1;
    }
    Ok(written)
}

#[allow(clippy::too_many_arguments)]
fn render_audio_file(
    project: &ezdit_model::Project,
    options: &ExportOptions<'_>,
    plan: &ExportPlan,
    settings: &ResolvedAudioSettings,
    path: &Path,
    warn: &mut impl FnMut(&str),
    callbacks: &ExportCallbacks<'_>,
    started: Instant,
) -> Result<u64, ExportError> {
    use std::io::Write;

    let file = std::fs::File::create(path).map_err(|error| ExportError::Write {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    let mut writer = std::io::BufWriter::with_capacity(1024 * 1024, file);
    let mut write_error: Option<String> = None;
    let mut frames_written = 0_u64;
    // Audio progress follows the same cadence as video (see progress_due)
    // instead of one channel send per mixdown chunk.
    let audio_started = Instant::now();
    let mut last_audio_progress_ms = 0_u64;
    let mut last_audio_percent = 0.0_f64;
    let cancel = options.cancel.cloned();
    let channels = usize::from(plan.audio_channels.max(1));

    let mix_settings = MixdownSettings {
        range: Some(AudioRange {
            start: plan.start,
            end: plan.end,
        }),
        sample_rate: Some(f64::from(plan.audio_sample_rate)),
        channels: Some(u32::from(plan.audio_channels)),
        chunk_seconds: Some(settings.chunk_seconds),
        decode_seconds: Some(settings.decode_seconds),
        master_volume: Some(settings.master_volume),
        has_audio: None,
        cancelled: Some(Box::new(move || {
            cancel.as_ref().is_some_and(CancelToken::is_cancelled)
        })),
    };

    let mut load = |asset: &ezdit_core::AssetId, from: f64, to: f64| {
        let buffer = options
            .media
            .decode_audio(
                asset,
                &AudioDecodeOptions {
                    start: Some(from),
                    end: Some(to),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(Some(to_planar(buffer)))
    };
    let mut emit = |chunk: ezdit_audio::plan::AudioChunk| {
        if write_error.is_some() {
            return;
        }
        let mut bytes = Vec::with_capacity(chunk.frames as usize * channels * 4);
        for frame in 0..chunk.frames as usize {
            for channel in 0..channels {
                let sample = chunk
                    .channels
                    .get(channel)
                    .and_then(|row| row.get(frame))
                    .copied()
                    .unwrap_or(0.0);
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        if let Err(error) = writer.write_all(&bytes) {
            write_error = Some(error.to_string());
            return;
        }
        frames_written = frames_written.saturating_add(chunk.frames);
        let audio_total = audio_frame_count(plan.duration, f64::from(plan.audio_sample_rate));
        let percent = overall_percent(
            ExportPhase::Audio,
            0,
            plan.frames,
            frames_written,
            audio_total,
        );
        let elapsed = millis(started);
        if progress_due(
            false,
            elapsed.saturating_sub(last_audio_progress_ms),
            last_audio_percent,
            percent,
        ) {
            last_audio_progress_ms = elapsed;
            last_audio_percent = percent;
            emit_progress(
                plan,
                ExportPhase::Audio,
                0,
                started,
                audio_started,
                frames_written,
                audio_total,
                0,
                callbacks,
            );
        }
    };

    let result = render_mixdown_chunks(project, &mix_settings, &mut load, &mut emit);
    if let Some(error) = write_error.take() {
        return Err(ExportError::Write {
            path: path.display().to_string(),
            message: error,
        });
    }
    let report = match result {
        Ok(report) => report,
        Err(ezdit_audio::plan::MixdownError::Cancelled) => {
            return Err(ExportError::Cancelled);
        }
    };
    for warning in report.warnings {
        warn(&warning);
    }
    if let Err(error) = writer.flush() {
        return Err(ExportError::Write {
            path: path.display().to_string(),
            message: error.to_string(),
        });
    }
    Ok(frames_written)
}

fn to_planar(buffer: AudioBuffer) -> DecodedAudio {
    let channels = usize::from(buffer.channels.max(1));
    let frames = buffer.samples.len() / channels;
    let mut planar = vec![Vec::with_capacity(frames); channels];
    for frame in 0..frames {
        for channel in 0..channels {
            let value = buffer
                .samples
                .get(frame * channels + channel)
                .copied()
                .unwrap_or(0.0);
            if let Some(row) = planar.get_mut(channel) {
                row.push(value);
            }
        }
    }
    DecodedAudio {
        sample_rate: f64::from(buffer.sample_rate),
        channels: planar,
    }
}

/// Whole-export fraction for a progress snapshot.
///
/// Audio preparation is a small early slice (2–5%), video frames the bulk
/// (5–95%), finalising 97% and done 100%, so the bar moves continuously
/// through every stage instead of holding at 0% through the mixdown and
/// hitting 100% before the file is even moved into place.
#[must_use]
pub(crate) fn overall_percent(
    phase: ExportPhase,
    frame: u64,
    frames: u64,
    audio_frames: u64,
    audio_total_frames: u64,
) -> f64 {
    match phase {
        ExportPhase::Preparing => 0.0,
        ExportPhase::Audio => {
            let fraction = if audio_total_frames > 0 {
                (audio_frames as f64 / audio_total_frames as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            // Snap the endpoints so the stage boundaries are exact
            // (`0.02 + 0.03` is not bit-identical to `0.05`).
            if fraction >= 1.0 {
                0.05
            } else {
                0.02 + 0.03 * fraction
            }
        }
        ExportPhase::Video => {
            let fraction = if frames > 0 {
                (frame as f64 / frames as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if fraction >= 1.0 {
                0.95
            } else if fraction <= 0.0 {
                0.05
            } else {
                0.05 + 0.90 * fraction
            }
        }
        ExportPhase::Finalizing => 0.97,
        ExportPhase::Done => 1.0,
    }
}

/// Whether a progress snapshot is due: at most every 50 ms normally (20 Hz),
/// or after 33 ms when the fraction moved by at least half a percent, or when
/// `force`d (first/last frame). This is the cadence that makes the bar feel
/// continuous without a channel send + filesystem stat per rendered frame.
#[must_use]
pub(crate) fn progress_due(force: bool, since_last_ms: u64, previous: f64, now: f64) -> bool {
    force
        || (since_last_ms >= 50 && now > previous)
        || (since_last_ms >= 33 && now - previous >= 0.005)
}

#[allow(clippy::too_many_arguments)]
fn emit_progress(
    plan: &ExportPlan,
    phase: ExportPhase,
    frame: u64,
    started: Instant,
    phase_started: Instant,
    audio_frames: u64,
    audio_total_frames: u64,
    encoded_bytes: u64,
    callbacks: &ExportCallbacks<'_>,
) {
    let Some(on_progress) = callbacks.on_progress else {
        return;
    };
    let elapsed_ms = millis(started);
    // Rate from this stage's own start: probe + audio time used to drag the
    // first video seconds' fps (and ETA) far below the real encode rate.
    let phase_elapsed_ms = millis(phase_started);
    let rate = if phase == ExportPhase::Video && frame > 0 && phase_elapsed_ms >= 250 {
        frame as f64 / (phase_elapsed_ms as f64 / 1000.0)
    } else {
        0.0
    };
    let progress = ExportProgress {
        phase: Some(phase),
        frame,
        frames: plan.frames,
        percent: overall_percent(phase, frame, plan.frames, audio_frames, audio_total_frames),
        elapsed_ms,
        fps: rate,
        eta_seconds: (rate > 0.0)
            .then(|| (plan.frames.saturating_sub(frame) as f64 / rate).max(0.0)),
        encoded_bytes,
        audio_frames,
        audio_total_frames,
        width: plan.width,
        height: plan.height,
    };
    on_progress(&progress);
}

fn millis(started: Instant) -> u64 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let millis = (started.elapsed().as_secs_f64() * 1000.0).round() as u64;
    millis
}

fn mime_type(container: ExportContainer) -> &'static str {
    match container {
        ExportContainer::Mp4 => "video/mp4",
        ExportContainer::Webm => "video/webm",
        ExportContainer::Gif => "image/gif",
    }
}

#[cfg(test)]
mod tests;
