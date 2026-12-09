//! GPU texture cache for decoded frames and webcam mattes.
//!
//! One RGBA texture per asset, uploaded only when the frame source reports a new identity. This
//! mirrors `src/engine/render/texture.ts`: scrubbing and 60 fps playback never re-upload an
//! unchanged frame, and the last good frame stays resident while the next one decodes.

use crate::yuv::{i420_to_rgba, nv12_to_rgba};
use crate::{FrameData, FrameRef, FrameSource};
use ezdit_core::{AssetId, ClipId};
use ezdit_scene::MatteFrame;
use std::collections::HashMap;

/// NV12 plane views sampled directly by the layer/background shaders.
#[derive(Clone)]
pub struct Nv12Planes {
    /// Luma plane view (`view` of the handle aliases this plane).
    pub y: wgpu::TextureView,
    /// Interleaved chroma plane view at half resolution.
    pub uv: wgpu::TextureView,
}

/// A cached frame texture ready to sample.
#[derive(Clone)]
pub struct TextureHandle {
    /// Texture view. For NV12 frames this aliases the luma plane; shaders branch on `nv12`.
    pub view: wgpu::TextureView,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Monotonic identity of this view, used by bind-group caches.
    pub id: u64,
    /// NV12 planes when the source frame is planar; `None` for RGBA/view frames.
    pub nv12: Option<Nv12Planes>,
}

/// A cached webcam alpha mask ready to sample.
#[derive(Clone)]
pub struct MatteHandle {
    /// R8 texture view; the layer shader reads `.r`.
    pub view: wgpu::TextureView,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Monotonic identity of this view, used by bind-group caches.
    pub id: u64,
}

struct Entry {
    handle: TextureHandle,
    identity: u64,
    /// Owned texture for CPU uploads or the GPU NV12 output; `None` for external views.
    texture: Option<wgpu::Texture>,
    /// Reused NV12 plane textures for the GPU converter.
    planes: Option<YuvPlanes>,
}

struct YuvPlanes {
    y: wgpu::Texture,
    uv: wgpu::Texture,
    y_view: wgpu::TextureView,
    uv_view: wgpu::TextureView,
}

/// Per-asset frame texture cache.
pub(crate) struct TextureCache {
    entries: HashMap<AssetId, Entry>,
    /// Scratch buffer reused by YUV conversion so steady-state frames do not allocate twice.
    rgba_scratch: Vec<u8>,
    next_id: std::cell::Cell<u64>,
}

impl TextureCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            rgba_scratch: Vec::new(),
            next_id: std::cell::Cell::new(1),
        }
    }

    fn allocate_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(self.next_id.get().wrapping_add(1));
        id
    }

    /// Uploads the current frame for an asset and returns its texture.
    ///
    /// Returns the previous texture when no frame is ready, and `None` when the asset has never
    /// produced a frame.
    pub(crate) fn ensure(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frames: &dyn FrameSource,
        asset: &AssetId,
        source_time: f64,
    ) -> Option<TextureHandle> {
        let Some(frame) = frames.frame(asset, source_time) else {
            return self.entries.get(asset).map(|entry| entry.handle.clone());
        };
        let identity = frames
            .frame_key(asset, source_time)
            .unwrap_or_else(|| frame.identity());

        if let Some(entry) = self.entries.get(asset)
            && entry.identity == identity
            && entry.handle.width == frame.width
            && entry.handle.height == frame.height
        {
            return Some(entry.handle.clone());
        }

        if frame.width == 0 || frame.height == 0 {
            return self.entries.get(asset).map(|entry| entry.handle.clone());
        }

        if let FrameData::RgbaView(view) = frame.data {
            let id = self.allocate_id();
            let handle = TextureHandle {
                view: view.clone(),
                width: frame.width,
                height: frame.height,
                id,
                nv12: None,
            };
            self.entries.insert(
                asset.clone(),
                Entry {
                    handle: handle.clone(),
                    identity,
                    texture: None,
                    planes: None,
                },
            );
            return Some(handle);
        }

        if let FrameData::Nv12 { y, uv } = frame.data {
            return self.ensure_nv12(
                device,
                queue,
                asset,
                identity,
                y,
                uv,
                frame.width,
                frame.height,
            );
        }

        // Take the scratch buffer out so the returned slice does not borrow `self` while the
        // entry map is updated. It is put back after the upload.
        let mut scratch = std::mem::take(&mut self.rgba_scratch);
        let pixels = rgba_bytes(&frame, &mut scratch);
        let Some(pixels) = pixels else {
            self.rgba_scratch = scratch;
            return self.entries.get(asset).map(|entry| entry.handle.clone());
        };

        if !self.entries.contains_key(asset) {
            let id = self.allocate_id();
            let (texture, view) = create_rgba_texture(device, frame.width, frame.height);
            self.entries.insert(
                asset.clone(),
                Entry {
                    handle: TextureHandle {
                        view,
                        width: frame.width,
                        height: frame.height,
                        id,
                        nv12: None,
                    },
                    identity,
                    texture: Some(texture),
                    planes: None,
                },
            );
        }
        let new_id = self.allocate_id();
        let Some(entry) = self.entries.get_mut(asset) else {
            self.rgba_scratch = scratch;
            return None;
        };

        let size_matches = entry.handle.width == frame.width && entry.handle.height == frame.height;
        if !size_matches {
            let id = new_id;
            let (texture, view) = create_rgba_texture(device, frame.width, frame.height);
            entry.texture = Some(texture);
            entry.handle = TextureHandle {
                view,
                width: frame.width,
                height: frame.height,
                id,
                nv12: None,
            };
        }

        if let Some(texture) = entry.texture.as_ref() {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                pixels,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(frame.width * 4),
                    rows_per_image: Some(frame.height),
                },
                wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        entry.identity = identity;
        let handle = entry.handle.clone();
        self.rgba_scratch = scratch;
        Some(handle)
    }

    /// Uploads NV12 planes for direct sampling by the layer/background shaders.
    ///
    /// The planes are exposed on the returned handle (`handle.nv12`) and converted in the
    /// sampling shader, eliminating the separate fullscreen YUV→RGBA pass, its intermediate
    /// 1080p RGBA texture traffic and its extra queue submit.
    #[allow(clippy::too_many_arguments)]
    fn ensure_nv12(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        asset: &AssetId,
        identity: u64,
        y: &[u8],
        uv: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureHandle> {
        let (w, h) = (width as usize, height as usize);
        let y_len = w.checked_mul(h)?;
        let uv_len = w.checked_mul(h.div_ceil(2))?;
        if width == 0 || height == 0 || y.len() < y_len || uv.len() < uv_len {
            return None;
        }
        let uv_width = width.div_ceil(2).max(1);
        let uv_height = height.div_ceil(2).max(1);
        let id = self.allocate_id();

        let ready = self.entries.get(asset).is_some_and(|entry| {
            entry.handle.width == width
                && entry.handle.height == height
                && entry
                    .planes
                    .as_ref()
                    .is_some_and(|planes| planes.y.width() == width && planes.y.height() == height)
        });
        if !ready {
            let y_tex = create_plane_texture(device, width, height, wgpu::TextureFormat::R8Unorm);
            let uv_tex =
                create_plane_texture(device, uv_width, uv_height, wgpu::TextureFormat::Rg8Unorm);
            let planes = YuvPlanes {
                y_view: y_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                uv_view: uv_tex.create_view(&wgpu::TextureViewDescriptor::default()),
                y: y_tex,
                uv: uv_tex,
            };
            let handle = TextureHandle {
                view: planes.y_view.clone(),
                width,
                height,
                id,
                nv12: Some(Nv12Planes {
                    y: planes.y_view.clone(),
                    uv: planes.uv_view.clone(),
                }),
            };
            self.entries.insert(
                asset.clone(),
                Entry {
                    handle,
                    identity: 0,
                    texture: None,
                    planes: Some(planes),
                },
            );
        }

        let entry = self.entries.get_mut(asset)?;
        if let Some(planes) = entry.planes.as_ref() {
            upload_plane(queue, &planes.y, y, width, height, 1);
            upload_plane(queue, &planes.uv, uv, uv_width, uv_height, 2);
        }
        entry.identity = identity;
        entry.handle.id = id;
        Some(entry.handle.clone())
    }

    /// Drops every cached texture.
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Returns tightly packed RGBA8 for any non-view frame, converting planes on the way.
fn rgba_bytes<'a>(frame: &'a FrameRef<'a>, scratch: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    let needed = frame.width as usize * frame.height as usize * 4;
    match frame.data {
        FrameData::RgbaView(_) => None,
        FrameData::Rgba(pixels) => (pixels.len() >= needed).then(|| &pixels[..needed]),
        FrameData::Nv12 { y, uv } => {
            *scratch = nv12_to_rgba(y, uv, frame.width, frame.height)?;
            (scratch.len() >= needed).then(|| &scratch[..needed])
        }
        FrameData::I420 { y, u, v } => {
            *scratch = i420_to_rgba(y, u, v, frame.width, frame.height)?;
            (scratch.len() >= needed).then(|| &scratch[..needed])
        }
    }
}

fn create_rgba_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ezdit-frame"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn create_plane_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ezdit-yuv-plane"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn upload_plane(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    data: &[u8],
    width: u32,
    height: u32,
    components: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * components),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

fn matte_identity(frame: &MatteFrame) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    frame.width.hash(&mut hasher);
    frame.height.hash(&mut hasher);
    frame.alpha.as_ptr().hash(&mut hasher);
    frame.alpha.len().hash(&mut hasher);
    hasher.finish()
}

struct MatteEntry {
    handle: MatteHandle,
    identity: u64,
    texture: wgpu::Texture,
}

/// Per-clip webcam alpha mask cache.
pub(crate) struct MatteCache {
    entries: HashMap<ClipId, MatteEntry>,
    next_id: std::cell::Cell<u64>,
}

impl MatteCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_id: std::cell::Cell::new(1),
        }
    }

    fn allocate_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(self.next_id.get().wrapping_add(1));
        id
    }

    /// Uploads a mask when its pixels or size changed.
    pub(crate) fn ensure(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        clip: &ClipId,
        frame: &MatteFrame,
    ) -> Option<MatteHandle> {
        if frame.width == 0 || frame.height == 0 {
            return self.entries.get(clip).map(|entry| entry.handle.clone());
        }
        let needed = frame.width as usize * frame.height as usize;
        if frame.alpha.len() < needed {
            return self.entries.get(clip).map(|entry| entry.handle.clone());
        }
        let identity = matte_identity(frame);
        if let Some(entry) = self.entries.get(clip)
            && entry.identity == identity
            && entry.handle.width == frame.width
            && entry.handle.height == frame.height
        {
            return Some(entry.handle.clone());
        }

        if !self.entries.contains_key(clip) {
            let id = self.allocate_id();
            let (texture, view) = create_matte_texture(device, frame.width, frame.height);
            self.entries.insert(
                clip.clone(),
                MatteEntry {
                    handle: MatteHandle {
                        view,
                        width: frame.width,
                        height: frame.height,
                        id,
                    },
                    identity,
                    texture,
                },
            );
        }
        let new_id = self.allocate_id();
        let entry = self.entries.get_mut(clip)?;
        if entry.handle.width != frame.width || entry.handle.height != frame.height {
            let id = new_id;
            let (texture, view) = create_matte_texture(device, frame.width, frame.height);
            entry.texture = texture;
            entry.handle = MatteHandle {
                view,
                width: frame.width,
                height: frame.height,
                id,
            };
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &entry.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.alpha[..needed],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.width),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );
        entry.identity = identity;
        Some(entry.handle.clone())
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
}

fn create_matte_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ezdit-matte"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::GpuContext;

    struct TestSource {
        pixels: Vec<u8>,
    }

    impl FrameSource for TestSource {
        fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
            Some(FrameRef::rgba(&self.pixels, 2, 2))
        }

        fn frame_key(&self, _asset: &AssetId, _time: f64) -> Option<u64> {
            Some(7)
        }
    }

    struct Missing;

    impl FrameSource for Missing {
        fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
            None
        }
    }

    #[test]
    fn the_cache_uploads_a_frame_and_keeps_it() {
        let context = GpuContext::new().expect("headless device");
        let asset = AssetId::from("clip");
        let source = TestSource {
            pixels: vec![255u8; 16],
        };
        let mut cache = TextureCache::new();
        let first = cache
            .ensure(&context.device, &context.queue, &source, &asset, 0.0)
            .expect("frame");
        assert_eq!((first.width, first.height), (2, 2));
        let second = cache
            .ensure(&context.device, &context.queue, &source, &asset, 0.1)
            .expect("frame");
        assert_eq!((second.width, second.height), (2, 2));
    }

    #[test]
    fn a_missing_frame_never_produces_a_texture() {
        let context = GpuContext::new().expect("headless device");
        let asset = AssetId::from("clip");
        let mut cache = TextureCache::new();
        assert!(
            cache
                .ensure(&context.device, &context.queue, &Missing, &asset, 0.0)
                .is_none()
        );
    }

    #[test]
    fn nv12_planes_are_exposed_for_direct_sampling() {
        struct Planes;
        impl FrameSource for Planes {
            fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
                // Neutral grey: limited-range mid luma and centred chroma.
                Some(FrameRef::nv12(&[128; 4], &[128; 2], 2, 2))
            }
        }
        let context = GpuContext::new().expect("headless device");
        let mut cache = TextureCache::new();
        let handle = cache
            .ensure(
                &context.device,
                &context.queue,
                &Planes,
                &AssetId::from("clip"),
                0.0,
            )
            .expect("the GPU converter produced a texture");
        assert_eq!((handle.width, handle.height), (2, 2));
        assert!(
            handle.nv12.is_some(),
            "NV12 frames expose planes for direct shader sampling"
        );
    }

    #[test]
    fn malformed_nv12_is_ignored() {
        struct Planes;
        impl FrameSource for Planes {
            fn frame<'a>(&'a self, _asset: &AssetId, _time: f64) -> Option<FrameRef<'a>> {
                Some(FrameRef::nv12(&[0; 2], &[0; 2], 4, 4))
            }
        }
        let context = GpuContext::new().expect("headless device");
        let mut cache = TextureCache::new();
        assert!(
            cache
                .ensure(
                    &context.device,
                    &context.queue,
                    &Planes,
                    &AssetId::from("clip"),
                    0.0
                )
                .is_none()
        );
    }
}
