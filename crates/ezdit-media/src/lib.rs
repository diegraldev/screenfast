//! FFmpeg probe, decode, seek, frame cache, filmstrips and waveforms.
//!
//! Decoding happens on worker threads; the UI thread only ever receives prepared [`FrameLease`]s
//! or CPU frames. The `demo` feature adds a procedural [`demo::DemoFrameSource`] so the shell and
//! renderer work before FFmpeg is wired up.

// `unsafe` is denied crate-wide except in the `trim` FFI module, which is
// the one place that must call glibc's `malloc_trim`. Media is an FFI crate
// (FFmpeg), so unlike the pure crates it cannot be blanket-`forbid`.
#![deny(unsafe_code)]

mod audio;
mod cache;
mod color;
mod decode;
mod engine;
mod filmstrip;
pub mod filmstrip_math;
pub mod fingerprint;
pub mod frame_math;
mod image_source;
mod media_kind;
mod probe;
mod trim;
pub mod waveform_math;

use ezdit_core::AssetId;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thiserror::Error;

pub use color::{ColorInfo, ColorMatrix, ColorRange, ColorTransfer};
pub use engine::MediaEngine;
pub use ezdit_model::{AssetMetadata, MediaKind, Rotation};
pub use frame_math::{
    DEFAULT_FRAME_CACHE_BYTES, DEFAULT_FRAME_CACHE_ENTRIES, DEFAULT_LOOK_AHEAD_FRAMES,
    MAX_PREVIEW_LEAD_SECS, PROTECTED_SLACK_SECS, frame_key, preview_lead_secs, protected_window,
};
pub use trim::trim_allocator;
pub use waveform_math::{MAX_PEAK_BUCKETS, MIN_PEAK_BUCKETS, PEAKS_PER_SECOND};

#[cfg(feature = "demo")]
pub mod demo;

/// Errors the media engine can return.
#[derive(Debug, Error)]
pub enum MediaError {
    /// The file could not be opened.
    #[error("Could not open {path}: {message}")]
    Open {
        /// Path involved.
        path: String,
        /// Underlying reason.
        message: String,
    },

    /// The container or codec is not supported.
    #[error("{path} uses a format this build cannot decode.")]
    Unsupported {
        /// Path involved.
        path: String,
    },

    /// Decoding failed mid-stream.
    #[error("Decoding stopped at {time:.2}s: {message}")]
    Decode {
        /// Source time where decoding failed.
        time: f64,
        /// Underlying reason.
        message: String,
    },

    /// The asset was not registered with the engine.
    #[error("That media asset is no longer in the project.")]
    NotFound,

    /// The asset has no video track.
    #[error("\"{name}\" has no video frames.")]
    NoVideo {
        /// Asset display name.
        name: String,
    },

    /// The asset has no audio track.
    #[error("\"{name}\" has no audio track.")]
    NoAudio {
        /// Asset display name.
        name: String,
    },

    /// A derived cache file could not be written.
    #[error("Could not write the media cache in {path}: {message}")]
    Cache {
        /// Cache directory involved.
        path: String,
        /// Underlying reason.
        message: String,
    },

    /// The request was cancelled by the caller.
    #[error("The media operation was cancelled.")]
    Cancelled,
}

impl MediaError {
    /// Builds a [`MediaError::Open`] from a path and any error display.
    pub(crate) fn open(path: &Path, error: impl std::fmt::Display) -> Self {
        Self::Open {
            path: path.display().to_string(),
            message: error.to_string(),
        }
    }

    /// Builds a [`MediaError::Decode`] at a source time.
    pub(crate) fn decode(time: f64, error: impl std::fmt::Display) -> Self {
        Self::Decode {
            time,
            message: error.to_string(),
        }
    }
}

/// Decoded pixels handed to the renderer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FramePixels {
    /// Tightly packed RGBA8, `width * height * 4` bytes.
    Rgba8 {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Pixel bytes.
        pixels: Vec<u8>,
    },
    /// NV12: full-size Y plane plus half-size interleaved UV plane.
    Nv12 {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Luma plane.
        y: Vec<u8>,
        /// Interleaved chroma plane.
        uv: Vec<u8>,
    },
}

impl FramePixels {
    /// Returns the frame size in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Rgba8 { width, height, .. } | Self::Nv12 { width, height, .. } => {
                (*width, *height)
            }
        }
    }

    /// Returns the approximate decoded size in bytes.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Rgba8 { pixels, .. } => pixels.len(),
            Self::Nv12 { y, uv, .. } => y.len() + uv.len(),
        }
    }

    /// Returns the RGBA bytes when this is an RGBA frame.
    #[must_use]
    pub fn as_rgba(&self) -> Option<&[u8]> {
        match self {
            Self::Rgba8 { pixels, .. } => Some(pixels),
            Self::Nv12 { .. } => None,
        }
    }

    /// Converts this frame to tightly packed RGBA8 using the frame's colour metadata.
    ///
    /// RGBA frames are cloned unchanged. YUV planes are converted with the signalled matrix and
    /// range, so BT.601 SD and BT.2020 HDR sources keep their colours instead of being forced
    /// through a single fixed matrix.
    #[must_use]
    pub fn to_rgba8(&self, color: &ColorInfo) -> Self {
        match self {
            Self::Rgba8 { .. } => self.clone(),
            Self::Nv12 {
                width,
                height,
                y,
                uv,
            } => {
                let rgba = nv12_to_rgba(*width, *height, y, uv, color)
                    .unwrap_or_else(|| vec![0; *width as usize * *height as usize * 4]);
                Self::Rgba8 {
                    width: *width,
                    height: *height,
                    pixels: rgba,
                }
            }
        }
    }
}

/// Converts tightly packed NV12 planes to RGBA8 with the frame's colour metadata.
///
/// NV12 gives every 2×2 block one chroma pair, so the loop walks blocks and converts four pixels
/// per loaded `u`/`v`; that halves the row/column arithmetic and removes three quarters of the
/// chroma loads compared to a pixel-by-pixel pass. The preview path skips this entirely by asking
/// FFmpeg for RGBA; this remains the fallback for callers that cached YUV planes.
fn nv12_to_rgba(
    width: u32,
    height: u32,
    y_plane: &[u8],
    uv_plane: &[u8],
    color: &ColorInfo,
) -> Option<Vec<u8>> {
    let width = width as usize;
    let height = height as usize;
    if y_plane.len() < width * height || uv_plane.len() < width * height / 2 {
        return None;
    }
    let (kr, kb) = match color.matrix {
        ColorMatrix::Bt601 => (0.299_f32, 0.114_f32),
        ColorMatrix::Bt2020 => (0.2627_f32, 0.0593_f32),
        _ => (0.2126_f32, 0.0722_f32),
    };
    let (y_offset, y_scale, uv_scale) = match color.range {
        ColorRange::Full => (0.0_f32, 1.0_f32, 1.0_f32),
        ColorRange::Limited => (16.0_f32, 255.0 / 219.0, 255.0 / 224.0),
    };
    let red_gain = 2.0 * (1.0 - kr);
    let blue_gain = 2.0 * (1.0 - kb);
    let green_kr = kr;
    let green_kb = kb;
    let green_denominator = (1.0 - kr - kb).max(0.01);
    let mut rgba = vec![0_u8; width * height * 4];
    let mut row = 0;
    while row < height {
        let mut col = 0;
        while col < width {
            let uv_index = (row / 2) * width + (col / 2) * 2;
            let u_byte = *uv_plane.get(uv_index)?;
            let v_byte = *uv_plane.get(uv_index + 1)?;
            let u = f32::from(u_byte) - 128.0;
            let v = f32::from(v_byte) - 128.0;
            let uu = u * uv_scale;
            let vv = v * uv_scale;
            let red = vv * red_gain;
            let blue = uu * blue_gain;

            let columns = (width - col).min(2);
            for column in 0..columns {
                for line in 0..(height - row).min(2) {
                    let at = (row + line) * width + col + column;
                    let yy = (f32::from(y_plane[at]) - y_offset) * y_scale;
                    let r = yy + red;
                    let b = yy + blue;
                    let g = (yy - green_kr * r - green_kb * b) / green_denominator;
                    let target = at * 4;
                    rgba[target] = clamp_byte(r);
                    rgba[target + 1] = clamp_byte(g);
                    rgba[target + 2] = clamp_byte(b);
                    rgba[target + 3] = 255;
                }
            }
            col += 2;
        }
        row += 2;
    }
    Some(rgba)
}

fn clamp_byte(value: f32) -> u8 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rounded = value.round().clamp(0.0, 255.0) as u8;
    rounded
}

/// A borrowed handle to a decoded frame.
///
/// The cache keeps its own reference while the frame is cached, so callers may use the pixels for
/// as long as they hold the lease. The pixels stay alive even when the cache evicts the entry;
/// they are freed when the last lease is dropped.
#[derive(Clone, Debug)]
pub struct FrameLease {
    /// Asset the frame came from.
    pub asset_id: AssetId,
    /// Presentation timestamp in source seconds.
    pub timestamp: f64,
    /// Duration in seconds; `0` for stills.
    pub duration: f64,
    /// `true` when this really is the frame at the requested time.
    pub exact: bool,
    /// Decoded pixels. Cheap to clone; the bytes are shared.
    pub pixels: Arc<FramePixels>,
    /// Colour matrix and transfer function from the stream/frame metadata.
    pub color: ColorInfo,
}

impl FrameLease {
    /// Releases the lease back to the cache. The lease is also released on drop.
    pub fn release(self) {
        drop(self);
    }

    /// Returns the frame size in pixels.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.pixels.size()
    }
}

/// Options for the media engine's caches.
#[derive(Clone, Copy, Debug)]
pub struct MediaEngineOptions {
    /// Byte budget for decoded frames. Defaults to [`DEFAULT_FRAME_CACHE_BYTES`].
    pub max_frame_bytes: usize,
    /// Hard cap on cached frames. Defaults to [`DEFAULT_FRAME_CACHE_ENTRIES`].
    pub max_frame_entries: usize,
    /// Frames decoded ahead during playback. Defaults to [`DEFAULT_LOOK_AHEAD_FRAMES`].
    pub look_ahead_frames: usize,
}

impl Default for MediaEngineOptions {
    fn default() -> Self {
        Self {
            max_frame_bytes: DEFAULT_FRAME_CACHE_BYTES,
            max_frame_entries: DEFAULT_FRAME_CACHE_ENTRIES,
            look_ahead_frames: DEFAULT_LOOK_AHEAD_FRAMES,
        }
    }
}

/// Filmstrip options.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug)]
pub struct FilmstripOptions {
    pub width: u32,
    pub height: u32,
    pub interval: f64,
    pub quality: f32,
}

impl Default for FilmstripOptions {
    fn default() -> Self {
        Self {
            width: 160,
            height: 0,
            interval: 1.0,
            quality: 0.72,
        }
    }
}

/// One filmstrip thumbnail.
#[derive(Clone, Debug, PartialEq)]
pub struct FilmstripFrame {
    /// Source time the thumbnail represents.
    pub time: f64,
    /// Encoded PNG bytes written to the bundle cache.
    pub png: Vec<u8>,
    /// File written under the bundle's `cache/` directory, when one is configured.
    pub path: Option<PathBuf>,
}

/// A filmstrip for a clip's source.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filmstrip {
    /// Thumbnail width.
    pub width: u32,
    /// Thumbnail height.
    pub height: u32,
    /// Thumbnails in time order.
    pub frames: Vec<FilmstripFrame>,
}

/// Waveform options.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug)]
pub struct WaveformOptions {
    pub buckets: Option<usize>,
    pub start: f64,
    pub end: f64,
}

impl Default for WaveformOptions {
    fn default() -> Self {
        Self {
            buckets: None,
            start: 0.0,
            end: f64::INFINITY,
        }
    }
}

/// Interleaved min/max waveform peaks in `-1..1`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Waveform {
    /// Source sample rate.
    pub sample_rate: u32,
    /// Source channel count.
    pub channels: u16,
    /// Duration of the decoded range in seconds.
    pub duration: f64,
    /// Range start in seconds.
    pub start: f64,
    /// Number of min/max pairs.
    pub buckets: usize,
    /// Interleaved min/max pairs.
    pub peaks: Vec<f32>,
}

/// Decoded PCM ready for the mixer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioBuffer {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u16,
    /// Interleaved f32 samples in `-1..1`.
    pub samples: Vec<f32>,
}

impl AudioBuffer {
    /// Returns the duration in seconds.
    #[must_use]
    pub fn duration(&self) -> f64 {
        if self.sample_rate == 0 || self.channels == 0 {
            0.0
        } else {
            self.samples.len() as f64 / (f64::from(self.sample_rate) * f64::from(self.channels))
        }
    }
}

/// Options for range audio decode.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AudioDecodeOptions {
    pub start: Option<f64>,
    pub end: Option<f64>,
}

/// How a frame request should trade latency for exactness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameRequest {
    /// Decode the exact frame displayed at the requested time.
    #[default]
    Exact,
    /// Return the nearest preceding keyframe first, then warm the exact frame.
    Scrub,
}

/// The media-engine seam consumed by render, audio, export and the UI.
///
/// Implementations must be safe to call from several worker threads.
pub trait MediaProvider: Send + Sync {
    /// Probes a file for metadata.
    fn probe(&self, path: &Path) -> Result<AssetMetadata, MediaError>;

    /// Returns a decoded frame at a source time.
    fn frame_lease(&self, asset: &AssetId, source_time: f64) -> Result<FrameLease, MediaError>;

    /// Decodes ahead of the playhead.
    fn prefetch(&self, asset: &AssetId, from: f64, frames: usize) -> Result<(), MediaError>;

    /// Builds a filmstrip and writes the PNGs into the bundle cache.
    fn filmstrip(
        &self,
        asset: &AssetId,
        options: &FilmstripOptions,
    ) -> Result<Filmstrip, MediaError>;

    /// Computes waveform peaks for a time range.
    fn waveform(&self, asset: &AssetId, options: &WaveformOptions) -> Result<Waveform, MediaError>;

    /// Decodes a range to interleaved f32 PCM.
    fn decode_audio(
        &self,
        asset: &AssetId,
        options: &AudioDecodeOptions,
    ) -> Result<AudioBuffer, MediaError>;
}

/// Fingerprint used to reuse persisted caches: name, size and last-modified time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaFingerprint {
    /// File name.
    pub name: String,
    /// Size in bytes.
    pub size: u64,
    /// Last modified time in Unix milliseconds.
    pub modified_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_engine_defaults_match_the_default_constants() {
        let options = MediaEngineOptions::default();
        assert_eq!(options.max_frame_bytes, DEFAULT_FRAME_CACHE_BYTES);
        assert_eq!(options.max_frame_entries, DEFAULT_FRAME_CACHE_ENTRIES);
        assert_eq!(options.look_ahead_frames, DEFAULT_LOOK_AHEAD_FRAMES);
        assert_eq!(DEFAULT_LOOK_AHEAD_FRAMES, 12);
        assert_eq!(DEFAULT_FRAME_CACHE_BYTES, 96 * 1024 * 1024);
    }

    #[test]
    fn audio_buffer_duration_uses_channels() {
        let buffer = AudioBuffer {
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.0; 96_000],
        };
        assert!((buffer.duration() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn frame_pixels_report_their_size() {
        let pixels = FramePixels::Rgba8 {
            width: 4,
            height: 2,
            pixels: vec![0; 32],
        };
        assert_eq!(pixels.size(), (4, 2));
        assert_eq!(pixels.byte_len(), 32);
    }

    #[test]
    fn nv12_conversion_uses_the_signalled_matrix_and_range() {
        let black = FramePixels::Nv12 {
            width: 2,
            height: 2,
            y: vec![16; 4],
            uv: vec![128; 2],
        };
        let FramePixels::Rgba8 { pixels, .. } = black.to_rgba8(&ColorInfo::default()) else {
            panic!("conversion returns RGBA");
        };
        assert!(
            pixels.chunks(4).all(|pixel| pixel == [0, 0, 0, 255]),
            "{pixels:?}"
        );

        let full = FramePixels::Nv12 {
            width: 2,
            height: 2,
            y: vec![255; 4],
            uv: vec![128; 2],
        };
        let color = ColorInfo {
            range: ColorRange::Full,
            ..ColorInfo::default()
        };
        let FramePixels::Rgba8 { pixels, .. } = full.to_rgba8(&color) else {
            panic!("conversion returns RGBA");
        };
        assert!(pixels.chunks(4).all(|pixel| pixel[..3] == [255, 255, 255]));
    }

    #[test]
    fn nv12_conversion_handles_two_by_two_blocks() {
        // Four luma samples sharing one chroma pair, both rows in one block.
        let frame = FramePixels::Nv12 {
            width: 4,
            height: 2,
            y: vec![16, 235, 16, 235, 235, 16, 235, 16],
            uv: vec![128, 128, 128, 128],
        };
        let FramePixels::Rgba8 { pixels, .. } = frame.to_rgba8(&ColorInfo::default()) else {
            panic!("conversion returns RGBA");
        };
        assert_eq!(pixels.len(), 4 * 2 * 4);
        assert_eq!(&pixels[0..4], [0, 0, 0, 255], "limited-range black");
        assert_eq!(&pixels[4..8], [255, 255, 255, 255], "limited-range white");
        assert_eq!(&pixels[16..20], [255, 255, 255, 255]);
        assert_eq!(&pixels[20..24], [0, 0, 0, 255]);
    }

    #[test]
    fn nv12_conversion_rejects_truncated_chroma() {
        let frame = FramePixels::Nv12 {
            width: 3,
            height: 2,
            y: vec![16; 6],
            uv: vec![128; 3],
        };
        let FramePixels::Rgba8 { pixels, .. } = frame.to_rgba8(&ColorInfo::default()) else {
            panic!("conversion returns RGBA");
        };
        assert_eq!(pixels.len(), 3 * 2 * 4);
        assert!(pixels.chunks(4).all(|pixel| pixel[..3] == [0, 0, 0]));
    }

    #[test]
    fn rgba_frames_convert_without_changing_pixels() {
        let frame = FramePixels::Rgba8 {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 4],
        };
        assert_eq!(frame.to_rgba8(&ColorInfo::default()), frame);
    }
}
