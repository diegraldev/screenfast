//! Render targets: the internal composited surface, the blur chain and readback.

use crate::{RenderError, RenderTarget};

/// Blur-pyramid targets for the background blur chain: half, quarter, eighth and
/// sixteenth resolution levels plus a second half-resolution target that holds the
/// shallower of the two results blended for fractional blur depths.
pub(crate) const BLUR_LEVELS: usize = 5;

/// An owned offscreen colour target.
pub struct OffscreenTarget {
    texture: wgpu::Texture,
    /// View used for rendering and sampling.
    pub view: wgpu::TextureView,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Texture format.
    pub format: wgpu::TextureFormat,
}

impl OffscreenTarget {
    /// Creates a target with the given format.
    pub fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<Self, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidTarget { width, height });
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ezdit-target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Ok(Self {
            texture,
            view,
            width,
            height,
            format,
        })
    }

    /// Borrows this target as a [`RenderTarget`].
    #[must_use]
    pub fn render_target(&self) -> RenderTarget<'_> {
        RenderTarget::new(&self.view, self.width, self.height, self.format)
    }

    /// Copies the target back to CPU RGBA8, un-padding the 256-byte row alignment.
    ///
    /// Blocks the calling thread; use it for thumbnails and tests, never in the preview loop.
    pub fn read_rgba(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<u8> {
        let unpadded = self.width as usize * 4;
        let padded = unpadded.div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ezdit-readback"),
            size: (padded * self.height as usize) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ezdit-readback"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded as u32),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));
        buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        let _ = device.poll(wgpu::PollType::wait_indefinitely());

        let mut out = vec![0u8; unpadded * self.height as usize];
        if let Ok(mapped) = buffer.get_mapped_range(..) {
            for row in 0..self.height as usize {
                let source = &mapped[row * padded..row * padded + unpadded];
                out[row * unpadded..(row + 1) * unpadded].copy_from_slice(source);
            }
        }
        buffer.unmap();
        out
    }
}

/// A reusable GPU→CPU readback buffer for one target size.
///
/// The preview renders every frame on a worker thread and copies it back; creating a staging
/// buffer per frame would allocate on every tick. This keeps one buffer sized to the target and
/// only recreates it when the target is resized.
pub struct TargetReader {
    buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    padded: usize,
}

impl TargetReader {
    /// Creates a readback buffer sized for `target`.
    pub fn new(device: &wgpu::Device, target: &OffscreenTarget) -> Result<Self, RenderError> {
        let padded = Self::padded_row(target.width);
        let size = (padded * target.height as usize) as wgpu::BufferAddress;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ezdit-readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Ok(Self {
            buffer,
            width: target.width,
            height: target.height,
            padded,
        })
    }

    fn padded_row(width: u32) -> usize {
        (width as usize * 4).div_ceil(256) * 256
    }

    /// Copies `target` back to tightly packed BGRA8/RGBA8 bytes.
    ///
    /// Blocks the calling thread until the GPU finishes; call it off the UI thread.
    pub fn read(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &OffscreenTarget,
    ) -> Vec<u8> {
        if target.width != self.width || target.height != self.height {
            return target.read_rgba(device, queue);
        }
        let unpadded = target.width as usize * 4;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ezdit-readback"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded as u32),
                    rows_per_image: Some(target.height),
                },
            },
            wgpu::Extent3d {
                width: target.width,
                height: target.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));
        self.buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        let _ = device.poll(wgpu::PollType::wait_indefinitely());

        let mut out = vec![0u8; unpadded * target.height as usize];
        if let Ok(mapped) = self.buffer.get_mapped_range(..) {
            for row in 0..target.height as usize {
                let source = &mapped[row * self.padded..row * self.padded + unpadded];
                out[row * unpadded..(row + 1) * unpadded].copy_from_slice(source);
            }
        }
        self.buffer.unmap();
        out
    }
}

/// Internal targets recreated only on resize.
pub(crate) struct TargetSet {
    /// The composited scene at render resolution.
    pub scene: OffscreenTarget,
    /// The scene after post-processing plus burned-in overlays, before the final present.
    pub overlay: OffscreenTarget,
    /// Half, quarter, eighth, sixteenth and a second half-resolution blur-pyramid target.
    pub blur: Vec<OffscreenTarget>,
}

impl TargetSet {
    pub(crate) fn new(device: &wgpu::Device, width: u32, height: u32) -> Result<Self, RenderError> {
        let scene = OffscreenTarget::new(device, width, height, wgpu::TextureFormat::Rgba8Unorm)?;
        let overlay = OffscreenTarget::new(device, width, height, wgpu::TextureFormat::Rgba8Unorm)?;
        let mut blur = Vec::with_capacity(BLUR_LEVELS);
        for divisor in [2, 4, 8, 16, 2] {
            blur.push(OffscreenTarget::new(
                device,
                (width / divisor).max(1),
                (height / divisor).max(1),
                wgpu::TextureFormat::Rgba8Unorm,
            )?);
        }
        Ok(Self {
            scene,
            overlay,
            blur,
        })
    }

    pub(crate) fn matches(&self, width: u32, height: u32) -> bool {
        self.scene.width == width && self.scene.height == height
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::GpuContext;

    #[test]
    fn zero_sized_targets_are_rejected() {
        let context = GpuContext::new().expect("headless device");
        let error = OffscreenTarget::new(&context.device, 0, 10, wgpu::TextureFormat::Rgba8Unorm)
            .err()
            .expect("invalid target");
        assert!(matches!(
            error,
            RenderError::InvalidTarget {
                width: 0,
                height: 10
            }
        ));
    }

    #[test]
    fn targets_are_recreated_only_on_resize() {
        let context = GpuContext::new().expect("headless device");
        let targets = TargetSet::new(&context.device, 64, 36).expect("targets");
        assert!(targets.matches(64, 36));
        assert!(!targets.matches(63, 36));
        assert_eq!(targets.blur.len(), BLUR_LEVELS);
        assert_eq!(targets.blur[0].width, 32);
        assert_eq!(targets.blur[2].width, 8);
        assert_eq!(targets.blur[3].width, 4);
        // The fifth target is the second half-resolution slot used by the blend.
        assert_eq!(targets.blur[4].width, 32);
    }

    #[test]
    fn targets_read_back_as_rgba() {
        let context = GpuContext::new().expect("headless device");
        let target = OffscreenTarget::new(&context.device, 4, 4, wgpu::TextureFormat::Rgba8Unorm)
            .expect("target");
        let render_target = target.render_target();
        assert_eq!(render_target.width, 4);
        let pixels = target.read_rgba(&context.device, &context.queue);
        assert_eq!(pixels.len(), 4 * 4 * 4);
    }
}
