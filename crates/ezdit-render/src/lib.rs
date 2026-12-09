//! wgpu compositor and WGSL passes consuming [`ezdit_scene::Scene`].
//!
//! The same compositor renders the live preview and exported frames; only the target differs.
//! Preview targets a shared texture (zero-copy into the Rune surface); export renders offscreen
//! and converts to NV12.
//!
//! Decoded frames arrive through [`FrameSource`]. The renderer never knows about FFmpeg or files.
//!
//! # Frame identity and the demo fallback
//!
//! [`ezdit_scene`] sets `SceneLayer::asset_id` to `clip.media_id` when a clip references real
//! media, and falls back to `clip.id` for fixture-backed demo clips (`media_id == None`). A
//! [`FrameSource`] therefore sees the clip id as the asset id for those clips: the demo source in
//! `ezdit-media` keys its frames by `ClipId::from(asset_id.as_str())` for exactly this reason. The
//! renderer treats both cases identically — it only asks the source for a frame and caches it under
//! that asset id.
//!
//! Sources should implement [`FrameSource::frame_key`] with a stable per-decoded-frame value.
//! Without a key the cache falls back to the identity of the borrowed frame data (slice pointer,
//! length and size), which is correct for immutable demo fixtures but not for buffers that mutate
//! in place.

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod background;
pub mod blur_pass;
pub mod caption_pass;
pub mod compositor;
pub mod cursor_pass;
pub mod device;
mod fade;
pub mod keystroke_pass;
mod layers;
pub mod post;
#[cfg(test)]
mod preview_effects;
pub mod targets;
mod text;
pub mod texture;
pub mod yuv;

use ezdit_core::{AssetId, Viewport};
use ezdit_model::{BlurBlock, Caption, KeystrokeChip, KeystrokeOverlayStyle};
use ezdit_scene::{MatteSource, RenderCursor, Scene};
use thiserror::Error;

pub use caption_pass::CaptionTheme;
pub use compositor::{Compositor, RENDER_SCALES, next_render_scale};
pub use device::GpuContext;
pub use targets::{OffscreenTarget, TargetReader};
pub use texture::{MatteHandle, Nv12Planes, TextureHandle};

/// Renderer errors.
#[derive(Debug, Error)]
pub enum RenderError {
    /// The GPU device was lost.
    #[error("The graphics device was lost; restart ezdit to continue.")]
    DeviceLost,

    /// The requested target size is invalid.
    #[error("The render target is {width}×{height}; both sides must be positive.")]
    InvalidTarget {
        /// Requested width.
        width: u32,
        /// Requested height.
        height: u32,
    },

    /// No GPU adapter is available.
    #[error("No graphics adapter was found; install or update your GPU driver to use ezdit.")]
    NoAdapter,

    /// Creating the device or a pipeline failed.
    #[error("Renderer setup failed: {message}")]
    Setup {
        /// Underlying reason.
        message: String,
    },
}

/// Pixel data for one decoded frame.
///
/// RGBA bytes are straight (not premultiplied) alpha. NV12 and I420 planes use BT.709 limited
/// range, the layout FFmpeg's default `yuv420p`/`nv12` output produces.
pub enum FrameData<'a> {
    /// A texture the media engine already uploaded; the compositor samples it directly.
    RgbaView(&'a wgpu::TextureView),
    /// Tightly packed RGBA8 rows, `width * 4` bytes each.
    Rgba(&'a [u8]),
    /// One full-resolution luma plane and one interleaved half-resolution UV plane.
    Nv12 {
        /// Luma plane, `width * height` bytes.
        y: &'a [u8],
        /// Interleaved U/V plane, `width * height / 2` bytes.
        uv: &'a [u8],
    },
    /// Three planar 8-bit planes.
    I420 {
        /// Luma plane, `width * height` bytes.
        y: &'a [u8],
        /// U plane, `width * height / 4` bytes.
        u: &'a [u8],
        /// V plane, `width * height / 4` bytes.
        v: &'a [u8],
    },
}

/// A decoded frame handed to the compositor.
pub struct FrameRef<'a> {
    /// Pixels, either already on the GPU or as CPU planes.
    pub data: FrameData<'a>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl<'a> FrameRef<'a> {
    /// Wraps tightly packed RGBA8 pixels.
    #[must_use]
    pub fn rgba(pixels: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data: FrameData::Rgba(pixels),
            width,
            height,
        }
    }

    /// Wraps an already uploaded texture view.
    #[must_use]
    pub fn rgba_view(view: &'a wgpu::TextureView, width: u32, height: u32) -> Self {
        Self {
            data: FrameData::RgbaView(view),
            width,
            height,
        }
    }

    /// Wraps NV12 planes.
    #[must_use]
    pub fn nv12(y: &'a [u8], uv: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data: FrameData::Nv12 { y, uv },
            width,
            height,
        }
    }

    /// Wraps I420 planes.
    #[must_use]
    pub fn i420(y: &'a [u8], u: &'a [u8], v: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data: FrameData::I420 { y, u, v },
            width,
            height,
        }
    }

    /// Stable identity used when the source does not provide a frame key.
    #[must_use]
    pub fn identity(&self) -> u64 {
        use std::hash::{Hash, Hasher};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.width.hash(&mut hasher);
        self.height.hash(&mut hasher);
        match &self.data {
            FrameData::RgbaView(view) => {
                (*view as *const wgpu::TextureView).hash(&mut hasher);
            }
            FrameData::Rgba(pixels) => {
                pixels.as_ptr().hash(&mut hasher);
                pixels.len().hash(&mut hasher);
            }
            FrameData::Nv12 { y, uv } => {
                y.as_ptr().hash(&mut hasher);
                y.len().hash(&mut hasher);
                uv.as_ptr().hash(&mut hasher);
                uv.len().hash(&mut hasher);
            }
            FrameData::I420 { y, u, v } => {
                for plane in [y, u, v] {
                    plane.as_ptr().hash(&mut hasher);
                    plane.len().hash(&mut hasher);
                }
            }
        }
        hasher.finish()
    }
}

/// The render ← media seam.
///
/// `source_time` is already in source-media seconds. Return `None` while a frame is not decoded
/// yet; the compositor draws the last uploaded frame (or the layer's background) instead of
/// stalling.
pub trait FrameSource {
    /// Returns the frame for an asset at a source time.
    ///
    /// `asset` is `clip.media_id` for real media and falls back to `clip.id` for demo clips.
    fn frame<'a>(&'a self, asset: &AssetId, source_time: f64) -> Option<FrameRef<'a>>;

    /// Optional stable identity. When unchanged, the compositor skips the texture upload.
    fn frame_key(&self, asset: &AssetId, source_time: f64) -> Option<u64> {
        let _ = (asset, source_time);
        None
    }
}

/// Where a frame is rendered.
pub struct RenderTarget<'a> {
    /// Target texture view.
    pub view: &'a wgpu::TextureView,
    /// Target width in pixels.
    pub width: u32,
    /// Target height in pixels.
    pub height: u32,
    /// Format of the target texture; previews and export both commonly use `Bgra8Unorm`.
    pub format: wgpu::TextureFormat,
}

impl<'a> RenderTarget<'a> {
    /// Creates a render target for a texture view.
    #[must_use]
    pub fn new(
        view: &'a wgpu::TextureView,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            view,
            width,
            height,
            format,
        }
    }
}

/// Burned-in overlay content for one frame.
///
/// Captions, keystroke chips and redaction blocks live on the project, not the resolved
/// [`Scene`], so the compositor receives them here. The scene still drives their timing: its
/// `time`, camera and spotlight are what the passes read.
pub struct Overlays<'a> {
    /// Caption list from the project.
    pub captions: &'a [Caption],
    /// Caption palette; defaults to Graphite & Bone.
    pub caption_theme: CaptionTheme,
    /// Keystroke chips from the project.
    pub keystrokes: &'a [KeystrokeChip],
    /// Keystroke overlay presentation, including the enabled flag.
    pub keystroke_style: Option<&'a KeystrokeOverlayStyle>,
    /// Redaction blur blocks from the project.
    pub blurs: &'a [BlurBlock],
    /// Project canvas width in project pixels; caption and chip textures are authored here.
    pub canvas_width: f64,
    /// Project canvas height in project pixels.
    pub canvas_height: f64,
}

impl Default for Overlays<'_> {
    fn default() -> Self {
        Self {
            captions: &[],
            caption_theme: CaptionTheme::default(),
            keystrokes: &[],
            keystroke_style: None,
            blurs: &[],
            canvas_width: 1920.0,
            canvas_height: 1080.0,
        }
    }
}

/// Options for one frame.
pub struct RenderOptions<'a> {
    /// Project → target mapping in target pixels; `None` renders 1:1 project pixels.
    pub viewport: Option<Viewport>,
    /// Synthetic cursor overlay (drawn by the overlay pass).
    pub cursor: Option<&'a RenderCursor>,
    /// Burn captions into the frame.
    pub captions: bool,
    /// Multiplies authored caption sizes.
    pub caption_scale: f64,
    /// Burn keystroke chips into the frame.
    pub keystrokes: bool,
    /// Multiplies authored keystroke sizes.
    pub keystroke_scale: f64,
    /// Webcam alpha masks.
    pub matte_source: Option<&'a dyn MatteSource>,
    /// Project overlay content (captions, chips and redaction blocks).
    pub overlays: Option<&'a Overlays<'a>>,
    /// Project frame rate; drives the camera motion-blur shutter.
    pub fps: f64,
}

impl Default for RenderOptions<'_> {
    fn default() -> Self {
        Self {
            viewport: None,
            cursor: None,
            captions: true,
            caption_scale: 1.0,
            keystrokes: true,
            keystroke_scale: 1.0,
            matte_source: None,
            overlays: None,
            fps: 60.0,
        }
    }
}

/// Renders one frame into a fresh compositor. Used for thumbnails and export.
pub fn render_frame(
    device: wgpu::Device,
    queue: wgpu::Queue,
    scene: &Scene,
    frames: &dyn FrameSource,
    options: &RenderOptions<'_>,
    target: &RenderTarget<'_>,
) -> Result<(), RenderError> {
    let mut compositor = Compositor::new(device, queue);
    compositor.resize(target.width, target.height)?;
    compositor.render(scene, frames, options, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_targets_explain_the_problem() {
        let error = RenderError::InvalidTarget {
            width: 0,
            height: 1080,
        };
        assert_eq!(
            error.to_string(),
            "The render target is 0×1080; both sides must be positive."
        );
    }

    #[test]
    fn frame_identity_is_stable_for_the_same_buffer() {
        let pixels = vec![0u8; 4 * 4];
        let first = FrameRef::rgba(&pixels, 2, 2);
        let second = FrameRef::rgba(&pixels, 2, 2);
        assert_eq!(first.identity(), second.identity());
    }

    #[test]
    fn frame_identity_changes_with_the_buffer() {
        let a = vec![0u8; 16];
        let b = vec![0u8; 16];
        assert_ne!(
            FrameRef::rgba(&a, 2, 2).identity(),
            FrameRef::rgba(&b, 2, 2).identity()
        );
    }
}
