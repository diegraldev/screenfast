//! Adapters between the shell and the engine crates.
//!
//! The media engine is the one implementation behind three seams: preview
//! frames ([`FrameSource`] via the preview renderer), realtime/offline audio
//! ([`ezdit_audio::AudioSource`]) and export ([`ezdit_export::ExportMedia`]).
//! These wrappers keep that wiring in one place so `app.rs` only moves
//! messages. Everything here is safe to call from worker threads: the engine
//! itself is `Send + Sync`, and the adapters only clone its `Arc`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ezdit_audio::{AudioError, AudioSource};
use ezdit_autoedit::{
    SFX_CLICK_ASSET_ID, SFX_CLICK_SECONDS, SFX_TYPING_ASSET_ID, SFX_TYPING_BED_SECONDS,
};
use ezdit_core::AssetId;
use ezdit_export::ExportMedia;
use ezdit_media::{
    AudioBuffer as MediaAudioBuffer, AudioDecodeOptions, FrameLease, FramePixels, MediaEngine,
    MediaProvider as MediaEngineProvider,
};
use ezdit_ml::{MatteInputFrame, MatteProgress, MlError, ProjectMattes};
use ezdit_model::{AssetMetadata, MediaKind, Project};

use crate::flows::matte::{MatteController, MatteError, MatteFrameSource, resolve_matte_settings};

/// The bundled click sound, embedded so SFX playback never depends on the
/// process working directory or on files inside a project bundle.
const CLICK_WAV: &[u8] = include_bytes!("../../../assets/sounds/click.wav");
/// The bundled typing bed, embedded for the same reason as [`CLICK_WAV`].
const TYPING_WAV: &[u8] = include_bytes!("../../../assets/sounds/typing.wav");

/// The embedded WAV bytes for a bundled SFX asset id, when the id is one.
#[must_use]
pub fn bundled_sfx_wav(asset: &AssetId) -> Option<&'static [u8]> {
    match asset.as_str() {
        SFX_CLICK_ASSET_ID => Some(CLICK_WAV),
        SFX_TYPING_ASSET_ID => Some(TYPING_WAV),
        _ => None,
    }
}

/// One decoded bundled sound: interleaved f32 frames at `sample_rate`.
struct BundledWav {
    sample_rate: u32,
    channels: u16,
    samples: Vec<f32>,
}

/// Parses a 16-bit PCM WAV (the bundled sounds are mono 48 kHz real recordings).
fn parse_bundled_wav(bytes: &[u8]) -> Option<BundledWav> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut format: Option<(u16, u32)> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12_usize;
    while offset + 8 <= bytes.len() {
        let chunk = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let body = bytes.get(offset + 8..(offset + 8).saturating_add(size))?;
        match chunk {
            b"fmt " if body.len() >= 16 => {
                let audio_format = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let bits = u16::from_le_bytes([body[14], body[15]]);
                if audio_format == 1 && bits == 16 && (1..=2).contains(&channels) {
                    format = Some((channels, sample_rate));
                }
            }
            b"data" => data = Some(body),
            _ => {}
        }
        offset += 8 + size + (size % 2);
    }
    let (channels, sample_rate) = format?;
    let data = data?;
    let frames = data.len() / (2 * usize::from(channels));
    let mut samples = Vec::with_capacity(frames * usize::from(channels));
    for frame in data[..frames * 2 * usize::from(channels)]
        .as_chunks::<2>()
        .0
    {
        let value = i16::from_le_bytes([frame[0], frame[1]]);
        samples.push(f32::from(value) / 32_768.0);
    }
    Some(BundledWav {
        sample_rate,
        channels,
        samples,
    })
}

/// Decodes `[start, end)` source seconds of a bundled SFX asset from the
/// embedded WAV, padded with silence past the end of the sound.
///
/// Returns `None` for ordinary assets, which decode through the media engine
/// as before. This is what makes preview and export audible for SFX clips in
/// any project: the clips reference `sfx-click` / `sfx-typing`, assets that
/// intentionally have no file in the project bundle.
pub fn decode_bundled_sfx(
    asset: &AssetId,
    start: f64,
    end: f64,
) -> Option<Result<ezdit_audio::AudioBuffer, AudioError>> {
    let bytes = bundled_sfx_wav(asset)?;
    let Some(wav) = parse_bundled_wav(bytes) else {
        return Some(Err(AudioError::Decode {
            message: "the bundled click/typing sound in this build is damaged; \
                      reinstall ScreenFast or regenerate it with `cargo xtask generate-sfx`"
                .to_owned(),
        }));
    };
    let channels = usize::from(wav.channels.max(1));
    let rate = f64::from(wav.sample_rate.max(1));
    let start = if start.is_finite() {
        start.max(0.0)
    } else {
        0.0
    };
    let end = if end.is_finite() {
        end.max(start)
    } else {
        start
    };
    let first = ((start * rate).floor() as usize).min(usize::MAX / channels);
    let wanted = ((end - start) * rate).ceil() as usize;
    let available = wav.samples.len() / channels;
    let mut samples = vec![0.0_f32; wanted.saturating_mul(channels)];
    if first < available {
        let count = wanted.min(available - first);
        samples[..count * channels]
            .copy_from_slice(&wav.samples[first * channels..(first + count) * channels]);
    }
    Some(Ok(ezdit_audio::AudioBuffer {
        sample_rate: wav.sample_rate,
        channels: wav.channels,
        samples,
    }))
}

/// Writes the embedded click/typing WAVs under `base_dir/sfx/` (only when the
/// on-disk copy differs) and registers them with the media engine, so every
/// other engine consumer (waveforms, asset lookup) sees real files too.
/// Playback and export do not depend on this succeeding: both decode the
/// embedded bytes directly via [`decode_bundled_sfx`].
///
/// Returns how many bundled sounds were registered.
pub fn ensure_bundled_sfx_registered(
    engine: &MediaEngine,
    base_dir: &Path,
) -> Result<usize, String> {
    let dir = base_dir.join("sfx");
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
    let bundled = [
        (
            SFX_CLICK_ASSET_ID,
            "click.wav",
            CLICK_WAV,
            SFX_CLICK_SECONDS,
        ),
        (
            SFX_TYPING_ASSET_ID,
            "typing.wav",
            TYPING_WAV,
            SFX_TYPING_BED_SECONDS,
        ),
    ];
    let mut count = 0_usize;
    for (id, name, bytes, duration) in bundled {
        let path = dir.join(name);
        let stale = std::fs::read(&path).map_or(true, |existing| existing != bytes);
        if stale {
            std::fs::write(&path, bytes)
                .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        }
        let metadata = AssetMetadata {
            kind: MediaKind::Audio,
            duration,
            width: 0,
            height: 0,
            fps: None,
            video_codec: None,
            audio_codec: Some("pcm_s16le".to_owned()),
            has_video: false,
            has_audio: true,
            rotation: 0,
            sample_rate: Some(48_000),
            channels: Some(1),
            bitrate: None,
            file_size: bytes.len() as u64,
            mime_type: "audio/wav".to_owned(),
        };
        engine
            .register(AssetId::from(id), &path, metadata)
            .map_err(|error| format!("could not register {name}: {error}"))?;
        count += 1;
    }
    Ok(count)
}

/// One built-in Canvas background preset, embedded in the binary so the
/// picker works from any working directory and in any project.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BundledBackground {
    /// Deterministic media id projects reference (`bg-img-sonoma-mesh`, …).
    pub asset_id: &'static str,
    /// Picker label.
    pub name: &'static str,
    /// File written under `<app_data>/backgrounds/…` on first use.
    pub file_name: &'static str,
    /// Image or video.
    pub kind: MediaKind,
    /// Embedded bytes.
    pub bytes: &'static [u8],
    /// 480×270 WebP preview shown in the picker tile.
    pub thumbnail: &'static [u8],
    /// Loop length in seconds for videos; `0.0` for still images.
    pub duration: f64,
    /// Pixel width of the source media.
    pub width: u32,
    /// Pixel height of the source media.
    pub height: u32,
    /// Dominant tile colours for the picker swatch fallback.
    pub from: &'static str,
    /// Dominant tile colours for the picker swatch fallback.
    pub to: &'static str,
}

/// Built-in still backgrounds: original procedural studio wallpapers
/// (macOS-style mesh gradients, aurora ribbons, liquid silk, frosted and
/// midnight studio sweeps), rendered analytically at 1920×1080 WebP
/// (see `assets/backgrounds/CREDITS.md`).
pub const BUNDLED_BACKGROUND_IMAGES: &[BundledBackground] = &[
    BundledBackground {
        asset_id: "bg-img-sonoma-mesh",
        name: "Sonoma Mesh",
        file_name: "sonoma-mesh.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/sonoma-mesh.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/sonoma-mesh.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#c026d3",
        to: "#f97316",
    },
    BundledBackground {
        asset_id: "bg-img-sequoia-aurora",
        name: "Sequoia Aurora",
        file_name: "sequoia-aurora.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/sequoia-aurora.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/sequoia-aurora.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#0f766e",
        to: "#34d399",
    },
    BundledBackground {
        asset_id: "bg-img-liquid-silk",
        name: "Liquid Silk",
        file_name: "liquid-silk.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/liquid-silk.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/liquid-silk.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#6d28d9",
        to: "#db2777",
    },
    BundledBackground {
        asset_id: "bg-img-obsidian-aurora",
        name: "Obsidian Aurora",
        file_name: "obsidian-aurora.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/obsidian-aurora.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/obsidian-aurora.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#134e4a",
        to: "#312e81",
    },
    BundledBackground {
        asset_id: "bg-img-sunset-abstract",
        name: "Sunset Abstract",
        file_name: "sunset-abstract.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/sunset-abstract.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/sunset-abstract.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#be185d",
        to: "#f59e0b",
    },
    BundledBackground {
        asset_id: "bg-img-frosted-studio",
        name: "Frosted Studio",
        file_name: "frosted-studio.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/frosted-studio.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/frosted-studio.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#f9a8d4",
        to: "#a5b4fc",
    },
    BundledBackground {
        asset_id: "bg-img-midnight-studio",
        name: "Midnight Studio",
        file_name: "midnight-studio.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/midnight-studio.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/midnight-studio.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#1d4ed8",
        to: "#0b1526",
    },
    BundledBackground {
        asset_id: "bg-img-slate-studio",
        name: "Slate Studio",
        file_name: "slate-studio.webp",
        kind: MediaKind::Image,
        bytes: include_bytes!("../../../assets/backgrounds/images/slate-studio.webp"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/slate-studio.webp"),
        duration: 0.0,
        width: 1920,
        height: 1080,
        from: "#475569",
        to: "#1e1b4b",
    },
];

/// Built-in looping video backgrounds: the same procedural studio artwork
/// in motion, H.264 yuv420p at 30 fps / 720p. Every motion term is a
/// function of a phase that advances by exactly 2π over the 4 s loop,
/// so the wrap point is seamless by construction. The scene builder wraps
/// `time % duration`, so the stored `duration` repeats them forever.
pub const BUNDLED_BACKGROUND_VIDEOS: &[BundledBackground] = &[
    BundledBackground {
        asset_id: "bg-vid-aurora-flow",
        name: "Aurora Flow",
        file_name: "aurora-flow.mp4",
        kind: MediaKind::Video,
        bytes: include_bytes!("../../../assets/backgrounds/videos/aurora-flow.mp4"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/aurora-flow.webp"),
        duration: 4.0,
        width: 1280,
        height: 720,
        from: "#0f766e",
        to: "#a78bfa",
    },
    BundledBackground {
        asset_id: "bg-vid-mesh-drift",
        name: "Mesh Drift",
        file_name: "mesh-drift.mp4",
        kind: MediaKind::Video,
        bytes: include_bytes!("../../../assets/backgrounds/videos/mesh-drift.mp4"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/mesh-drift.webp"),
        duration: 4.0,
        width: 1280,
        height: 720,
        from: "#7c3aed",
        to: "#f97316",
    },
    BundledBackground {
        asset_id: "bg-vid-silk-waves",
        name: "Silk Waves",
        file_name: "silk-waves.mp4",
        kind: MediaKind::Video,
        bytes: include_bytes!("../../../assets/backgrounds/videos/silk-waves.mp4"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/silk-waves.webp"),
        duration: 4.0,
        width: 1280,
        height: 720,
        from: "#6d28d9",
        to: "#2563eb",
    },
    BundledBackground {
        asset_id: "bg-vid-sunset-glow",
        name: "Sunset Glow",
        file_name: "sunset-glow.mp4",
        kind: MediaKind::Video,
        bytes: include_bytes!("../../../assets/backgrounds/videos/sunset-glow.mp4"),
        thumbnail: include_bytes!("../../../assets/backgrounds/thumbs/sunset-glow.webp"),
        duration: 4.0,
        width: 1280,
        height: 720,
        from: "#e11d63",
        to: "#f59e0b",
    },
];

/// Lazily decoded picker thumbnails, built once from the embedded 480×270
/// previews (decoding twelve tiny WebPs on first use, never per frame).
static BUNDLED_THUMBNAILS: std::sync::OnceLock<
    std::collections::HashMap<&'static str, rune::NativeSurface>,
> = std::sync::OnceLock::new();

/// The decoded preview surface for a bundled background, when it has one.
///
/// The first call decodes every embedded thumbnail once and caches the surfaces
/// for the process; the picker then draws real previews instead of swatches.
#[must_use]
pub fn bundled_thumbnail(asset_id: &str) -> Option<&'static rune::NativeSurface> {
    let cache = BUNDLED_THUMBNAILS.get_or_init(|| {
        let mut surfaces = std::collections::HashMap::new();
        for preset in BUNDLED_BACKGROUND_IMAGES
            .iter()
            .chain(BUNDLED_BACKGROUND_VIDEOS)
        {
            let surface = rune::NativeSurface::new();
            let decoded =
                image::load_from_memory_with_format(preset.thumbnail, image::ImageFormat::WebP)
                    .ok()
                    .map(|image| image.to_rgba8());
            if let Some(rgba) = decoded {
                let (width, height) = (rgba.width(), rgba.height());
                let mut bgra = Vec::with_capacity(rgba.as_raw().len());
                for pixel in rgba.pixels() {
                    bgra.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
                }
                let frame = rune::native_surface::ByteFrame {
                    width,
                    height,
                    format: rune::native_surface::Format::Bgra,
                    color: rune::native_surface::ColorInfo::default(),
                    planes: [bgra, Vec::new()],
                };
                if surface.push_bytes(frame, 1).is_ok() {
                    surfaces.insert(preset.asset_id, surface);
                }
            }
        }
        surfaces
    });
    cache.get(asset_id)
}

/// The bundled background preset for a deterministic id, when it is one.
#[must_use]
pub fn bundled_background(asset: &AssetId) -> Option<&'static BundledBackground> {
    BUNDLED_BACKGROUND_IMAGES
        .iter()
        .chain(BUNDLED_BACKGROUND_VIDEOS)
        .find(|preset| preset.asset_id == asset.as_str())
}

/// Writes the embedded backgrounds under `base_dir/backgrounds/{images,videos}/`
/// (only when the on-disk copy differs) and registers them with the media
/// engine, exactly like [`ensure_bundled_sfx_registered`], so preview and
/// export resolve the deterministic `bg-…` ids from any working directory.
///
/// Returns how many bundled backgrounds were registered.
pub fn ensure_bundled_backgrounds_registered(
    engine: &MediaEngine,
    base_dir: &Path,
) -> Result<usize, String> {
    let mut count = 0_usize;
    for preset in BUNDLED_BACKGROUND_IMAGES
        .iter()
        .chain(BUNDLED_BACKGROUND_VIDEOS)
    {
        let subdir = match preset.kind {
            MediaKind::Image => "images",
            _ => "videos",
        };
        let dir = base_dir.join("backgrounds").join(subdir);
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("could not create {}: {error}", dir.display()))?;
        let path = dir.join(preset.file_name);
        let stale = std::fs::read(&path).map_or(true, |existing| existing != preset.bytes);
        if stale {
            std::fs::write(&path, preset.bytes)
                .map_err(|error| format!("could not write {}: {error}", path.display()))?;
        }
        let (video_codec, audio_codec, mime_type): (Option<&str>, Option<&str>, &str) =
            match preset.kind {
                MediaKind::Image => (None, None, "image/webp"),
                _ => (Some("h264"), None, "video/mp4"),
            };
        let metadata = AssetMetadata {
            kind: preset.kind,
            duration: preset.duration,
            width: preset.width,
            height: preset.height,
            fps: if preset.kind == MediaKind::Video {
                Some(30.0)
            } else {
                None
            },
            video_codec: video_codec.map(|codec| codec.to_owned()),
            audio_codec: audio_codec.map(|codec| codec.to_owned()),
            has_video: preset.kind == MediaKind::Video,
            has_audio: false,
            rotation: 0,
            sample_rate: None,
            channels: None,
            bitrate: None,
            file_size: preset.bytes.len() as u64,
            mime_type: mime_type.to_owned(),
        };
        engine
            .register(AssetId::from(preset.asset_id), &path, metadata)
            .map_err(|error| format!("could not register {}: {error}", preset.file_name))?;
        count += 1;
    }
    Ok(count)
}

/// Spawns the bundled-assets materialisation on a background thread.
///
/// Cold start pays nothing for the embedded SFX beds and background presets:
/// the thread writes the files under `base_dir` and registers them with the
/// engine after the window is already up. Playback of SFX decodes the
/// embedded bytes directly, export materialises a background on demand
/// ([`EngineExportMedia::frame_lease`]), and a project opened in the first
/// frames simply retries once registration lands.
pub fn spawn_bundled_assets_materialisation(engine: Arc<MediaEngine>, base_dir: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("ezdit-bundled-assets".to_owned())
        .spawn(move || {
            if let Err(error) = ensure_bundled_sfx_registered(&engine, &base_dir) {
                tracing::warn!(%error, "bundled SFX sounds could not be prepared on disk");
            }
            if let Err(error) = ensure_bundled_backgrounds_registered(&engine, &base_dir) {
                tracing::warn!(%error, "bundled backgrounds could not be prepared on disk");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "the bundled-assets thread could not start");
    }
}

/// Releases every registered media asset the given project does not use.
///
/// Called when a project is loaded/switched (and would serve a close): the
/// new project's active asset ids — its persisted `assets`, every clip's
/// `media_id`, and its background asset — are diffed against the engine's
/// registry, and [`MediaEngine::remove_asset`] drops the rest so FFmpeg
/// decoders, preview pumps and cached frames from the previous project do
/// not leak into the new one. Bundled SFX (`sfx-click`/`sfx-typing`) and
/// bundled backgrounds are always kept: they are shared by every project
/// and re-registering them per switch would be wasteful.
///
/// Returns the removed asset ids, in registry (sorted) order.
pub fn release_stale_project_assets(
    engine: &MediaEngine,
    project: &ezdit_model::Project,
) -> Vec<AssetId> {
    let mut keep: std::collections::HashSet<AssetId> = std::collections::HashSet::new();
    if let Some(asset) = project.background.asset_id.as_ref() {
        keep.insert(asset.clone());
    }
    if let Some(assets) = project.assets.as_deref() {
        for asset in assets {
            keep.insert(asset.id.clone());
        }
    }
    for clip in project.clips() {
        if let Some(media_id) = clip.media_id.as_ref() {
            keep.insert(media_id.clone());
        }
    }
    keep.insert(AssetId::from(SFX_CLICK_ASSET_ID));
    keep.insert(AssetId::from(SFX_TYPING_ASSET_ID));
    for preset in BUNDLED_BACKGROUND_IMAGES
        .iter()
        .chain(BUNDLED_BACKGROUND_VIDEOS)
    {
        keep.insert(AssetId::from(preset.asset_id));
    }

    let mut removed = Vec::new();
    for asset in engine.registered_asset_ids() {
        if !keep.contains(&asset) {
            engine.remove_asset(&asset);
            removed.push(asset);
        }
    }
    removed
}

/// Materialises and registers one bundled background on demand (export
/// fallback for projects saved anywhere); `true` when the id is bundled.
fn ensure_one_bundled_background(engine: &MediaEngine, asset: &AssetId) -> bool {
    if engine.asset_path(asset).is_some() {
        return true;
    }
    let Some(preset) = bundled_background(asset) else {
        return false;
    };
    let subdir = match preset.kind {
        MediaKind::Image => "images",
        _ => "videos",
    };
    let dir = app_data_dir().join("backgrounds").join(subdir);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let path = dir.join(preset.file_name);
    let stale = std::fs::read(&path).map_or(true, |existing| existing != preset.bytes);
    if stale && std::fs::write(&path, preset.bytes).is_err() {
        return false;
    }
    ensure_bundled_backgrounds_registered(engine, &app_data_dir()).is_ok()
}

/// Decodes audio for playback, captions and export through the media engine.
pub struct EngineAudioSource {
    engine: Arc<MediaEngine>,
}

impl EngineAudioSource {
    /// Wraps a shared media engine.
    #[must_use]
    pub fn new(engine: Arc<MediaEngine>) -> Self {
        Self { engine }
    }
}

impl AudioSource for EngineAudioSource {
    fn decode(
        &self,
        asset: &AssetId,
        start: f64,
        end: f64,
    ) -> Result<ezdit_audio::AudioBuffer, AudioError> {
        // Bundled SFX ids have no media file; serve them from the embedded
        // WAVs so preview (and captions) hear clicks and typing anywhere.
        if let Some(Ok(buffer)) = decode_bundled_sfx(asset, start, end) {
            return Ok(buffer);
        }
        let options = AudioDecodeOptions {
            start: Some(start.max(0.0)),
            end: Some(end.max(start.max(0.0))),
        };
        let buffer: MediaAudioBuffer =
            self.engine
                .decode_audio(asset, &options)
                .map_err(|error| AudioError::Decode {
                    message: error.to_string(),
                })?;
        Ok(ezdit_audio::AudioBuffer {
            sample_rate: buffer.sample_rate,
            channels: buffer.channels,
            samples: buffer.samples,
        })
    }
}

/// The export media seam over the media engine.
pub struct EngineExportMedia {
    engine: Arc<MediaEngine>,
}

impl EngineExportMedia {
    /// Wraps a shared media engine.
    #[must_use]
    pub fn new(engine: Arc<MediaEngine>) -> Self {
        Self { engine }
    }
}

impl ExportMedia for EngineExportMedia {
    fn frame_lease(
        &self,
        asset: &AssetId,
        source_time: f64,
    ) -> Result<FrameLease, ezdit_media::MediaError> {
        match self.engine.frame_lease(asset, source_time) {
            Ok(lease) => Ok(lease),
            Err(error) => {
                // A project saved with a built-in background must export on
                // any machine: materialise + register the embedded preset
                // once, then retry the decode.
                if ensure_one_bundled_background(&self.engine, asset) {
                    self.engine.frame_lease(asset, source_time)
                } else {
                    Err(error)
                }
            }
        }
    }

    fn decode_audio(
        &self,
        asset: &AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<MediaAudioBuffer, ezdit_media::MediaError> {
        // Same embedded fallback as preview, so exported files carry the
        // click and typing sounds too.
        let duration = match asset.as_str() {
            SFX_CLICK_ASSET_ID => SFX_CLICK_SECONDS,
            SFX_TYPING_ASSET_ID => SFX_TYPING_BED_SECONDS,
            _ => 0.0,
        };
        if duration > 0.0
            && let Some(Ok(buffer)) = decode_bundled_sfx(
                asset,
                options.start.unwrap_or(0.0),
                options.end.unwrap_or(duration),
            )
        {
            return Ok(buffer);
        }
        self.engine.decode_audio(asset, options)
    }

    fn prefetch(
        &self,
        asset: &AssetId,
        from: f64,
        frames: usize,
    ) -> Result<(), ezdit_media::MediaError> {
        self.engine.prefetch(asset, from, frames)
    }
}

/// The matte frame seam over the media engine: decodes one RGBA frame at a
/// source time for the segmentation worker. Runs only on worker threads
/// (preview preparation and export), never on the UI thread.
pub struct EngineMatteFrames {
    engine: Arc<MediaEngine>,
}

impl EngineMatteFrames {
    /// Wraps a shared media engine.
    #[must_use]
    pub fn new(engine: Arc<MediaEngine>) -> Self {
        Self { engine }
    }
}

impl MatteFrameSource for EngineMatteFrames {
    fn frame(&self, asset: &AssetId, source_time: f64) -> Result<MatteInputFrame, MatteError> {
        let lease = self.engine.frame_lease(asset, source_time).map_err(|error| {
            tracing::warn!(asset = %asset, source_time, %error, "webcam matte frame decode failed");
            MatteError::Ml(MlError::Matte {
                message: format!(
                    "Could not decode the webcam frame at {source_time:.2}s to blur its background: {error}"
                ),
            })
        })?;
        let (width, height, rgba) = frame_pixels_to_rgba(&lease).ok_or_else(|| {
            MatteError::Ml(MlError::Matte {
                message: "The webcam frame could not be read for background blur.".to_owned(),
            })
        })?;
        Ok(MatteInputFrame {
            width,
            height,
            rgba,
        })
    }
}

/// Prepares fresh offline mattes for export (every enabled webcam clip).
///
/// Returns an empty source when no clip needs segmentation. Fails loudly
/// ([`MatteError`]) when blur is requested but the model is missing or a
/// frame cannot be decoded, so exports never silently drop the blur.
pub fn export_matte_source(
    engine: &Arc<MediaEngine>,
    project: &Project,
    models_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(MatteProgress),
) -> Result<ProjectMattes, MatteError> {
    let controller = MatteController::new(resolve_matte_settings(models_dir));
    let frames = EngineMatteFrames::new(Arc::clone(engine));
    controller.prepare_export(project, &frames, cancel, on_progress)
}

/// Converts decoded pixels to tightly packed RGBA8 for the preview cache.
///
/// The compositor also accepts NV12 directly during export; preview keeps an
/// owned RGBA copy so [`ezdit_render::FrameSource::frame`] can hand out a
/// plain borrowed slice from the renderer's own cache.
#[must_use]
pub fn frame_pixels_to_rgba(lease: &FrameLease) -> Option<(u32, u32, Vec<u8>)> {
    match lease.pixels.to_rgba8(&lease.color) {
        FramePixels::Rgba8 {
            width,
            height,
            pixels,
        } => Some((width, height, pixels)),
        FramePixels::Nv12 { .. } => None,
    }
}

/// The per-user data folder (`$XDG_DATA_HOME/ezdit`, else
/// `~/.local/share/ezdit`, else a folder under the temp directory).
///
/// In unit tests each call site gets a unique temp folder so headless runs
/// never touch the developer's real library.
#[must_use]
pub fn app_data_dir() -> PathBuf {
    #[cfg(test)]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let stamp = COUNTER.fetch_add(1, Ordering::Relaxed);
        return std::env::temp_dir().join(format!("ezdit-app-test-{}-{stamp}", std::process::id()));
    }
    #[allow(unreachable_code)]
    app_data_dir_real()
}

#[cfg(not(test))]
fn app_data_dir_real() -> PathBuf {
    if let Some(value) = std::env::var_os("EZDIT_APP_DATA_DIR") {
        let path = PathBuf::from(value);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    if let Some(value) = std::env::var_os("XDG_DATA_HOME") {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return path.join("ezdit");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home);
        if !path.as_os_str().is_empty() {
            return path.join(".local/share/ezdit");
        }
    }
    std::env::temp_dir().join("ezdit")
}

#[cfg(test)]
fn app_data_dir_real() -> PathBuf {
    std::env::temp_dir().join("ezdit")
}

/// The folder holding one bundle per project.
#[must_use]
pub fn projects_root(app_data: &Path) -> PathBuf {
    app_data.join("projects")
}

/// A filesystem-safe bundle folder name for a project.
#[must_use]
pub fn bundle_folder_name(project: &ezdit_model::Project) -> String {
    let safe: String = project
        .name
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let stem = safe.trim().trim_matches('.');
    let stem = if stem.is_empty() {
        "Untitled project"
    } else {
        stem
    };
    format!("{stem}.ezdit")
}

/// The default bundle path for a project that has not been filed yet.
#[must_use]
pub fn default_bundle_path(app_data: &Path, project: &ezdit_model::Project) -> PathBuf {
    projects_root(app_data).join(bundle_folder_name(project))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_limited_black_maps_to_black() {
        let lease = FrameLease {
            asset_id: AssetId::from("black"),
            timestamp: 0.0,
            duration: 0.1,
            exact: true,
            pixels: Arc::new(FramePixels::Nv12 {
                width: 2,
                height: 2,
                y: vec![16; 4],
                uv: vec![128; 2],
            }),
            color: ezdit_media::ColorInfo::default(),
        };
        let (w, h, rgba) = frame_pixels_to_rgba(&lease).expect("frame");
        assert_eq!((w, h), (2, 2));
        assert!(rgba.chunks(4).all(|px| px == [0, 0, 0, 255]), "{rgba:?}");
    }

    #[test]
    fn audio_source_reports_missing_assets() {
        let source = EngineAudioSource::new(Arc::new(MediaEngine::new(Default::default())));
        let error = source
            .decode(&AssetId::from("nope"), 0.0, 1.0)
            .expect_err("missing asset");
        assert!(error.to_string().contains("no longer"), "{error}");
    }

    #[test]
    fn bundled_sfx_decode_from_embedded_bytes_without_registration() {
        // A media engine with nothing registered, run from any working
        // directory: SFX ids must still decode, because the bytes are in
        // the binary. This is the preview-silence regression.
        let engine = Arc::new(MediaEngine::new(Default::default()));
        let source = EngineAudioSource::new(Arc::clone(&engine));

        let click = source
            .decode(&AssetId::from(SFX_CLICK_ASSET_ID), 0.0, SFX_CLICK_SECONDS)
            .expect("click decodes");
        assert_eq!(click.sample_rate, 48_000);
        assert_eq!(click.channels, 1);
        let click_peak = click
            .samples
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0_f32, f32::max);
        assert!(
            (click_peak - 0.5).abs() < 0.02,
            "click peak {click_peak} should sit at -6 dBFS"
        );

        // A window into the middle of the typing bed is audible, and a
        // window past its end decodes as silence instead of failing.
        let typing = source
            .decode(&AssetId::from(SFX_TYPING_ASSET_ID), 1.0, 1.5)
            .expect("typing decodes");
        assert!(
            typing.samples.iter().any(|sample| *sample != 0.0),
            "typing bed must not be silent"
        );
        let past_end = source
            .decode(&AssetId::from(SFX_TYPING_ASSET_ID), 99.0, 99.1)
            .expect("past-the-end window decodes as padding");
        assert!(past_end.samples.iter().all(|sample| *sample == 0.0));

        // The export seam serves the same embedded sounds.
        let export = EngineExportMedia::new(engine);
        let exported = export
            .decode_audio(
                &AssetId::from(SFX_CLICK_ASSET_ID),
                &AudioDecodeOptions {
                    start: Some(0.0),
                    end: Some(SFX_CLICK_SECONDS),
                },
            )
            .expect("export click decodes");
        assert!(
            exported.samples.iter().any(|sample| *sample != 0.0),
            "exported click must not be silent"
        );
    }

    fn sfx_clip(
        id: &str,
        media: &str,
        start: f64,
        duration: f64,
        source_in: f64,
    ) -> ezdit_model::Clip {
        ezdit_model::Clip {
            id: ezdit_core::ClipId::from(id),
            name: id.to_owned(),
            kind: ezdit_model::ClipKind::Audio,
            start,
            duration,
            source_in,
            media_id: Some(AssetId::from(media)),
            transform: Default::default(),
            keyframes: Default::default(),
            volume: 1.0,
            fade_in: 0.001,
            fade_out: 0.003,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: Default::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn sfx_project_mixdown_has_sound_at_the_cue_positions() {
        use ezdit_core::{ProjectId, TrackId};
        use ezdit_model::{Extra, Track, TrackKind};

        // One click at 1 s, one typing bed at 2 s (starting 0.5 s into the
        // bed): the exact shape `apply_sfx_from_telemetry` generates.
        let mut project = ezdit_model::Project::blank(ProjectId::from("project"), "Project");
        project.tracks = vec![
            Track {
                id: TrackId::from("track-sfx"),
                kind: TrackKind::Audio,
                name: "SFX".to_owned(),
                muted: false,
                locked: false,
                clips: vec![sfx_clip(
                    "click-0",
                    SFX_CLICK_ASSET_ID,
                    1.0,
                    SFX_CLICK_SECONDS,
                    0.0,
                )],
                extra: Extra::new(),
            },
            Track {
                id: TrackId::from("track-sfx-keys"),
                kind: TrackKind::Audio,
                name: "SFX · keys".to_owned(),
                muted: false,
                locked: false,
                clips: vec![sfx_clip("keys-0", SFX_TYPING_ASSET_ID, 2.0, 1.0, 0.5)],
                extra: Extra::new(),
            },
        ];

        let source = EngineAudioSource::new(Arc::new(MediaEngine::new(Default::default())));
        let buffer =
            ezdit_audio::render_mixdown(&project, &source, &ezdit_audio::MixdownOptions::default())
                .expect("mixdown renders");
        let rate = buffer.sample_rate as usize;
        let peak_in = |from: f64, to: f64| -> f32 {
            let lo = (from * rate as f64) as usize * 2;
            let hi = ((to * rate as f64) as usize * 2).min(buffer.samples.len());
            buffer.samples[lo..hi]
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0_f32, f32::max)
        };

        assert_eq!(
            peak_in(0.0, 0.9),
            0.0,
            "nothing should sound before the first cue"
        );
        assert!(
            peak_in(1.0, 1.03) > 0.05,
            "click cue at 1s must produce non-zero samples"
        );
        assert!(
            peak_in(2.0, 3.0) > 0.05,
            "typing cue at 2s must produce non-zero samples"
        );
        assert_eq!(
            peak_in(1.2, 1.9),
            0.0,
            "silence between cues must stay silent (cues are positioned, not smeared)"
        );
    }

    #[test]
    fn bundled_sfx_materialise_and_register_real_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "ezdit-sfx-materialise-{}-{stamp}",
            std::process::id()
        ));
        let engine = MediaEngine::new(Default::default());
        let count = ensure_bundled_sfx_registered(&engine, &base).expect("sfx prepared");
        assert_eq!(count, 2);

        for (id, name) in [
            (SFX_CLICK_ASSET_ID, "click.wav"),
            (SFX_TYPING_ASSET_ID, "typing.wav"),
        ] {
            let path = engine
                .asset_path(&AssetId::from(id))
                .expect("asset registered");
            assert_eq!(path, base.join("sfx").join(name));
            let on_disk = std::fs::read(&path).expect("materialised file");
            assert_eq!(
                on_disk.as_slice(),
                bundled_sfx_wav(&AssetId::from(id)).expect("bundled")
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bundled_backgrounds_materialise_and_register_real_files() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "ezdit-bg-materialise-{}-{stamp}",
            std::process::id()
        ));
        let engine = MediaEngine::new(Default::default());
        let count = ensure_bundled_backgrounds_registered(&engine, &base).expect("bgs prepared");
        assert_eq!(count, 12);
        assert_eq!(BUNDLED_BACKGROUND_IMAGES.len(), 8);
        assert_eq!(BUNDLED_BACKGROUND_VIDEOS.len(), 4);

        for preset in BUNDLED_BACKGROUND_IMAGES
            .iter()
            .chain(BUNDLED_BACKGROUND_VIDEOS)
        {
            let id = AssetId::from(preset.asset_id);
            assert_eq!(bundled_background(&id), Some(preset));
            let path = engine.asset_path(&id).expect("asset registered");
            assert!(path.starts_with(base.join("backgrounds")), "{path:?}");
            let on_disk = std::fs::read(&path).expect("materialised file");
            assert_eq!(on_disk.as_slice(), preset.bytes, "{}", preset.file_name);
            assert!(!on_disk.is_empty());
            let metadata = engine.asset_metadata(&id).expect("metadata");
            assert_eq!(metadata.kind, preset.kind);
            assert_eq!(metadata.duration, preset.duration);
            if preset.kind == MediaKind::Video {
                assert!(metadata.duration > 0.0, "video loops need their duration");
                assert!(metadata.has_video);
            }
        }
        assert!(bundled_background(&AssetId::from("bg-nope")).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn project_switch_removes_stale_assets_but_keeps_bundled_and_active() {
        use ezdit_core::{ProjectId, TrackId};
        use ezdit_model::{Extra, ProjectAsset, Track, TrackKind};

        let engine = MediaEngine::new(Default::default());
        let metadata = || AssetMetadata::image(2, 2, "image/png");
        for id in [
            "stale-a",
            "stale-b",
            "project-asset",
            "clip-asset",
            SFX_CLICK_ASSET_ID,
            SFX_TYPING_ASSET_ID,
            "bg-img-sonoma-mesh",
            "bg-vid-sunset-glow",
        ] {
            engine
                .register(AssetId::from(id), "/nonexistent/test-media", metadata())
                .expect("register");
        }

        // The new project uses `project-asset` (persisted asset), `clip-asset`
        // (a clip's media_id) and the bundled sonoma-mesh still as its background.
        let mut project = ezdit_model::Project::blank(ProjectId::from("p"), "Next");
        project.background.asset_id = Some(AssetId::from("bg-img-sonoma-mesh"));
        project.assets = Some(vec![ProjectAsset {
            id: AssetId::from("project-asset"),
            name: "project-asset.png".to_owned(),
            rel_path: None,
            abs_path: None,
            fingerprint: String::new(),
            metadata: metadata(),
            extra: Extra::new(),
        }]);
        project.tracks = vec![Track {
            id: TrackId::from("track-1"),
            kind: TrackKind::Video,
            name: "V1".to_owned(),
            muted: false,
            locked: false,
            clips: vec![sfx_clip("clip-0", "clip-asset", 0.0, 1.0, 0.0)],
            extra: Extra::new(),
        }];

        let removed = release_stale_project_assets(&engine, &project);
        assert_eq!(
            removed,
            vec![AssetId::from("stale-a"), AssetId::from("stale-b")],
            "only the previous project's assets are released"
        );
        for kept in [
            "project-asset",
            "clip-asset",
            SFX_CLICK_ASSET_ID,
            SFX_TYPING_ASSET_ID,
            "bg-img-sonoma-mesh",
            "bg-vid-sunset-glow",
        ] {
            assert!(
                engine.asset_metadata(&AssetId::from(kept)).is_some(),
                "{kept} must stay registered"
            );
        }
        for gone in ["stale-a", "stale-b"] {
            assert!(
                engine.asset_metadata(&AssetId::from(gone)).is_none(),
                "{gone} must be forgotten"
            );
        }

        // Switching to an empty project releases its project assets too, but
        // bundled SFX/backgrounds always survive.
        let empty = ezdit_model::Project::blank(ProjectId::from("q"), "Empty");
        let removed = release_stale_project_assets(&engine, &empty);
        assert_eq!(
            removed,
            vec![AssetId::from("clip-asset"), AssetId::from("project-asset")]
        );
        assert!(
            engine
                .asset_metadata(&AssetId::from(SFX_CLICK_ASSET_ID))
                .is_some()
        );
        assert!(
            engine
                .asset_metadata(&AssetId::from("bg-img-sonoma-mesh"))
                .is_some()
        );
    }

    #[test]
    fn bundled_backgrounds_are_real_decodable_assets_with_real_previews() {
        assert_eq!(BUNDLED_BACKGROUND_IMAGES.len(), 8);
        assert_eq!(BUNDLED_BACKGROUND_VIDEOS.len(), 4);
        let mut ids = std::collections::HashSet::new();
        for preset in BUNDLED_BACKGROUND_IMAGES
            .iter()
            .chain(BUNDLED_BACKGROUND_VIDEOS)
        {
            assert!(ids.insert(preset.asset_id), "duplicate {}", preset.asset_id);
            assert!(
                !preset.bytes.is_empty() && preset.bytes.len() < 2_000_000,
                "{} bytes out of budget: {}",
                preset.asset_id,
                preset.bytes.len()
            );
            assert!(
                !preset.thumbnail.is_empty() && preset.thumbnail.len() < 100_000,
                "{} thumbnail out of budget: {}",
                preset.asset_id,
                preset.thumbnail.len()
            );
            let thumb =
                image::load_from_memory_with_format(preset.thumbnail, image::ImageFormat::WebP)
                    .unwrap_or_else(|error| {
                        panic!("{} thumbnail decodes: {error}", preset.asset_id)
                    });
            assert_eq!(
                (thumb.width(), thumb.height()),
                (480, 270),
                "{}",
                preset.asset_id
            );
            assert!(
                bundled_thumbnail(preset.asset_id).is_some(),
                "{} picker surface",
                preset.asset_id
            );
        }
        for preset in BUNDLED_BACKGROUND_IMAGES {
            let image = image::load_from_memory_with_format(preset.bytes, image::ImageFormat::WebP)
                .unwrap_or_else(|error| panic!("{} decodes: {error}", preset.asset_id));
            assert_eq!(
                (image.width(), image.height()),
                (preset.width, preset.height),
                "{}",
                preset.asset_id
            );
            assert_eq!((preset.width, preset.height), (1920, 1080));
            assert_eq!(preset.duration, 0.0);
        }
        for preset in BUNDLED_BACKGROUND_VIDEOS {
            assert!(preset.duration > 0.0, "{} loop length", preset.asset_id);
            assert!(
                preset.width >= 1152 && preset.height >= 648,
                "{} is at least 648p",
                preset.asset_id
            );
            // MP4 container: `ftyp` box at offset 4.
            assert_eq!(&preset.bytes[4..8], b"ftyp", "{}", preset.asset_id);
        }
    }
}
