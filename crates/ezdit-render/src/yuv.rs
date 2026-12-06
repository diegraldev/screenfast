//! BT.709 YUV plane conversion.
//!
//! Decoders hand video to the compositor as NV12 or I420 planes. This module converts them to
//! straight-alpha RGBA8 on the CPU so the texture cache has one upload path. The conversion is
//! pure and unit-tested; a GPU compute path can replace it behind the same function when the
//! media engine starts handing out plane textures.

/// Minimum luma value in BT.709 limited range.
const Y_MIN: f32 = 16.0;
/// Luma range in BT.709 limited range.
const Y_RANGE: f32 = 219.0;
/// Chroma centre for 8-bit limited range.
const C_BIAS: f32 = 128.0;
/// Chroma range in BT.709 limited range.
const C_RANGE: f32 = 224.0;

/// Converts one BT.709 limited-range Y/Cb/Cr triple to straight RGBA.
#[must_use]
pub fn ycbcr_to_rgba(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let luma = (f32::from(y) - Y_MIN) / Y_RANGE;
    let blue = (f32::from(cb) - C_BIAS) / C_RANGE;
    let red = (f32::from(cr) - C_BIAS) / C_RANGE;

    let r = luma + 1.5748 * red;
    let g = luma - 0.187_324 * blue - 0.468_124 * red;
    let b = luma + 1.855_6 * blue;
    [to_byte(r), to_byte(g), to_byte(b), 255]
}

fn to_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn index_stride(width: u32) -> usize {
    (width as usize).max(1)
}

/// GPU BT.709 converter for NV12 planes.
///
/// The decoder hands NV12 to the renderer; this pass uploads the two planes and writes a
/// straight-alpha RGBA8 texture in one fullscreen draw, so no CPU `swscale` colour conversion
/// runs on the frame path. The CPU helpers below stay for tests and other callers.
pub(crate) struct YuvConverter {
    sampler: wgpu::Sampler,
    pipeline: wgpu::RenderPipeline,
}

impl YuvConverter {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-yuv"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/yuv.wgsl").into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-yuv-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-yuv-pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { sampler, pipeline }
    }

    /// Builds a reusable bind group for converting `y`/`uv` planes into `output`.
    pub(crate) fn create_bind_group(
        &self,
        device: &wgpu::Device,
        y: &wgpu::Texture,
        uv: &wgpu::Texture,
    ) -> wgpu::BindGroup {
        let y_view = y.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv.create_view(&wgpu::TextureViewDescriptor::default());
        let layout = self.pipeline.get_bind_group_layout(0);
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ezdit-yuv-bind"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// Converts `y`/`uv` planes into `output_view`, a `Rgba8Unorm` render attachment, using a cached bind group.
    pub(crate) fn convert_with_bind_group(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bind_group: &wgpu::BindGroup,
        output_view: &wgpu::TextureView,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ezdit-yuv-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ezdit-yuv-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: output_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit(Some(encoder.finish()));
    }

    /// Converts `y`/`uv` planes into `output`, a `Rgba8Unorm` render attachment.
    #[allow(dead_code)]
    pub(crate) fn convert(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        y: &wgpu::Texture,
        uv: &wgpu::Texture,
        output: &wgpu::Texture,
    ) {
        let output_view = output.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.create_bind_group(device, y, uv);
        self.convert_with_bind_group(device, queue, &bind_group, &output_view);
    }
}

/// Converts an NV12 frame into tightly packed RGBA8.
///
/// Returns `None` when the plane sizes do not match `width × height`, so a malformed decode
/// never reads past the buffer.
#[must_use]
pub fn nv12_to_rgba(y: &[u8], uv: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let y_len = w.checked_mul(h)?;
    let uv_stride = index_stride(width.div_ceil(2) * 2);
    let uv_len = uv_stride.checked_mul(h.div_ceil(2))?;
    if y.len() < y_len || uv.len() < uv_len {
        return None;
    }
    let mut out = vec![0u8; y_len.checked_mul(4)?];
    for row in 0..h {
        let y_row = row * w;
        let uv_row = (row / 2) * uv_stride;
        for col in 0..w {
            let uv_index = uv_row + (col / 2) * 2;
            let u = *uv.get(uv_index)?;
            let v = *uv.get(uv_index + 1)?;
            let pixel = ycbcr_to_rgba(*y.get(y_row + col)?, u, v);
            let target = (y_row + col) * 4;
            out.get_mut(target..target + 4)?.copy_from_slice(&pixel);
        }
    }
    Some(out)
}

/// Converts an I420 frame into tightly packed RGBA8.
///
/// Returns `None` when the plane sizes do not match `width × height`.
#[must_use]
pub fn i420_to_rgba(y: &[u8], u: &[u8], v: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let y_len = w.checked_mul(h)?;
    let chroma_w = w.div_ceil(2);
    let chroma_h = h.div_ceil(2);
    let chroma_len = chroma_w.checked_mul(chroma_h)?;
    if y.len() < y_len || u.len() < chroma_len || v.len() < chroma_len {
        return None;
    }
    let mut out = vec![0u8; y_len.checked_mul(4)?];
    for row in 0..h {
        let y_row = row * w;
        let chroma_row = (row / 2) * chroma_w;
        for col in 0..w {
            let chroma_index = chroma_row + col / 2;
            let pixel = ycbcr_to_rgba(
                *y.get(y_row + col)?,
                *u.get(chroma_index)?,
                *v.get(chroma_index)?,
            );
            let target = (y_row + col) * 4;
            out.get_mut(target..target + 4)?.copy_from_slice(&pixel);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_grey_is_neutral() {
        // Limited-range black and white, and the neutral chroma centre.
        assert_eq!(ycbcr_to_rgba(16, 128, 128), [0, 0, 0, 255]);
        assert_eq!(ycbcr_to_rgba(235, 128, 128), [255, 255, 255, 255]);
    }

    #[test]
    fn chroma_moves_the_expected_channel() {
        let red = ycbcr_to_rgba(128, 128, 240);
        assert!(red[0] > 200);
        assert!(red[1] < 120);
        let blue = ycbcr_to_rgba(128, 240, 128);
        assert!(blue[2] > 200);
        assert!(blue[1] < 160);
    }

    #[test]
    fn nv12_converts_every_pixel() {
        let y = [16u8, 235, 16, 235];
        let uv = [128u8, 128, 128, 128];
        let rgba = nv12_to_rgba(&y, &uv, 2, 2).expect("valid planes");
        assert_eq!(rgba.len(), 16);
        assert_eq!(&rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&rgba[4..8], &[255, 255, 255, 255]);
    }

    #[test]
    fn i420_converts_every_pixel() {
        let y = [16u8; 4];
        let u = [128u8];
        let v = [128u8];
        let rgba = i420_to_rgba(&y, &u, &v, 2, 2).expect("valid planes");
        assert_eq!(rgba.len(), 16);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [0, 0, 0, 255])
        );
    }

    #[test]
    fn malformed_planes_are_rejected() {
        assert!(nv12_to_rgba(&[0; 3], &[128; 2], 2, 2).is_none());
        assert!(i420_to_rgba(&[16; 4], &[], &[128], 2, 2).is_none());
        assert!(nv12_to_rgba(&[], &[], 0, 0).is_none());
    }
}
