//! Layer pass: one draw call per visible clip through the SDF shader.

use crate::background::{sampler_entry, texture_entry, uniform_entry};
use crate::texture::{MatteHandle, TextureHandle};
use ezdit_core::Viewport;
use ezdit_model::CropRect;
use ezdit_scene::SceneLayer;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LayerUniform {
    rect: [f32; 4],
    resolution: [f32; 4],
    settings: [f32; 4],
    shadow: [f32; 4],
    uv_rect: [f32; 4],
    frame: [f32; 4],
    frame_color: [f32; 4],
    mask_a: [f32; 4],
    mask_b: [f32; 4],
    border_color: [f32; 4],
    matte: [f32; 4],
    /// x = 1 when the frame is NV12 and must be converted in-shader from the plane bindings.
    yuv: [f32; 4],
    /// Webcam background blur: x = enabled, y = strength in `0..=1`.
    background_blur: [f32; 4],
    /// 3D zoom tilt: pitch rad, yaw rad, perspective distance px, Z-roll rad.
    tilt: [f32; 4],
}

impl LayerUniform {
    fn zeroed() -> Self {
        Self {
            rect: [0.0; 4],
            resolution: [0.0; 4],
            settings: [0.0; 4],
            shadow: [0.0; 4],
            uv_rect: [0.0; 4],
            frame: [0.0; 4],
            frame_color: [0.0; 4],
            mask_a: [0.0; 4],
            mask_b: [0.0; 4],
            border_color: [0.0; 4],
            matte: [0.0; 4],
            yuv: [0.0; 4],
            background_blur: [0.0; 4],
            tilt: [0.0; 4],
        }
    }
}

struct CachedBind {
    texture: u64,
    matte: u64,
    group: wgpu::BindGroup,
}

/// Which layers one draw call paints.
///
/// The Lens post warp must never touch the webcam, so while it is active the
/// compositor draws [`Self::NonWebcam`] layers, runs the post pass, then draws
/// [`Self::Webcam`] layers on top. [`Self::All`] is the single-draw path used
/// whenever the lens is inactive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LayerFilter {
    /// Every layer, in scene order.
    #[default]
    All,
    /// Only non-webcam layers (screen/video/etc.).
    NonWebcam,
    /// Only webcam layers.
    Webcam,
}

impl LayerFilter {
    fn matches(self, layer: &SceneLayer) -> bool {
        match self {
            Self::All => true,
            Self::NonWebcam => !layer.is_webcam,
            Self::Webcam => layer.is_webcam,
        }
    }
}

/// The layer pipeline plus its per-slot uniform buffers and bind group cache.
pub(crate) struct LayerPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    blank_matte: wgpu::TextureView,
    blank_rgba: wgpu::TextureView,
    blank_uv: wgpu::TextureView,
    uniforms: Vec<wgpu::Buffer>,
    bind_groups: Vec<Option<CachedBind>>,
    visible: Vec<usize>,
}

impl LayerPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-layers"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/layer.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-layers-layout"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                texture_entry(2),
                texture_entry(3),
                texture_entry(4),
                texture_entry(5),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-layers-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-layers-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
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
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-layers-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let blank_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ezdit-matte-blank"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let blank_matte = blank_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let make_blank = |label: &'static str, format: wgpu::TextureFormat| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let blank_rgba = make_blank("ezdit-layer-blank-rgba", wgpu::TextureFormat::Rgba8Unorm);
        let blank_uv = make_blank("ezdit-layer-blank-uv", wgpu::TextureFormat::Rg8Unorm);
        Self {
            pipeline,
            layout,
            sampler,
            blank_matte,
            blank_rgba,
            blank_uv,
            uniforms: Vec::new(),
            bind_groups: Vec::new(),
            visible: Vec::new(),
        }
    }

    /// Draws the visible layers selected by `filter` in one render pass.
    ///
    /// Uniform buffers and bind groups stay indexed by the layer's position in
    /// `layers`, so a filtered second draw (the webcam after the Lens post
    /// pass) reuses the same slots without allocating.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        layers: &[SceneLayer],
        textures: &[Option<TextureHandle>],
        mattes: &[Option<MatteHandle>],
        filter: LayerFilter,
        viewport: Viewport,
        width: u32,
        height: u32,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        let scale = viewport.scale.max(0.000_1);
        let offset_x = viewport.offset_x;
        let offset_y = viewport.offset_y;
        self.visible.clear();

        for (index, layer) in layers.iter().enumerate() {
            if !filter.matches(layer) {
                continue;
            }
            let Some(texture) = textures.get(index).and_then(Option::as_ref) else {
                continue;
            };
            let layer_width = layer.width * scale;
            let layer_height = layer.height * scale;
            if layer_width < 0.5 || layer_height < 0.5 {
                continue;
            }
            let x = offset_x + layer.x * scale;
            let y = offset_y + layer.y * scale;
            let radius = layer.radius * scale;
            // Dynamic depth shadow: the more the plane tilts/rolls and the higher the
            // window lifts, the deeper and softer its drop shadow reads, shifted
            // opposite the lean. Derived from values already in hand — no extra pass
            // or allocation, and exactly the authored shadow when flat.
            let tilt_magnitude = layer.tilt_x.abs() + layer.tilt_y.abs() + layer.tilt_z.abs() * 0.5;
            let tilt_depth = if layer.perspective > 0.0 {
                (tilt_magnitude * 3.0).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let depth_shadow = tilt_depth.max(layer.shadow_lift.clamp(0.0, 1.0));
            let shadow_opacity = (layer.shadow_opacity + 0.35 * depth_shadow).min(0.95);
            let shadow_blur = layer.shadow_blur * scale * (1.0 + 0.8 * depth_shadow);
            let shadow_offset = layer.shadow_offset_y * scale * (1.0 + 0.6 * depth_shadow);
            let shadow_offset_x = layer.shadow_offset_x * scale * (1.0 + 0.5 * depth_shadow);
            let shadow_pad = if shadow_opacity > 0.0 {
                shadow_blur.abs() * 2.0 + shadow_offset.abs() + shadow_offset_x.abs() + 2.0
            } else {
                0.0
            };
            let frame_pad = if layer.frame > 0 {
                layer.frame_pad * scale
            } else {
                0.0
            };
            let expand = shadow_pad.max(frame_pad) + 1.0;
            let mask_radius = layer.mask_radius * scale;
            let mask_feather = (layer.mask_feather * scale).max(0.75);
            let border_width = layer.border_width * scale;

            let crop = CropRect {
                x: layer.crop_x,
                y: layer.crop_y,
                width: layer.crop_width,
                height: layer.crop_height,
            };
            let uv = ezdit_scene::layout::fit_cover_uv(
                f64::from(texture.width),
                f64::from(texture.height),
                layer.width,
                layer.height,
                Some(&crop),
            );
            let frame_color = crate::background::hex_to_rgb(&layer.frame_color);
            let border_color = crate::background::hex_to_rgb(&layer.border_color);
            let matte = mattes.get(index).and_then(Option::as_ref);

            let uniform = LayerUniform {
                rect: [x as f32, y as f32, layer_width as f32, layer_height as f32],
                resolution: [width as f32, height as f32, 0.0, 0.0],
                settings: [
                    layer.rotation as f32,
                    expand as f32,
                    radius as f32,
                    layer.opacity as f32,
                ],
                shadow: [
                    shadow_opacity as f32,
                    shadow_blur.max(0.001) as f32,
                    shadow_offset as f32,
                    shadow_offset_x as f32,
                ],
                uv_rect: [uv.x as f32, uv.y as f32, uv.width as f32, uv.height as f32],
                frame: [f32::from(layer.frame), frame_pad as f32, 0.0, 0.0],
                frame_color: [frame_color[0], frame_color[1], frame_color[2], 1.0],
                mask_a: [
                    f32::from(layer.mask_kind),
                    f32::from(layer.mask_next_kind),
                    layer.mask_morph as f32,
                    mask_radius as f32,
                ],
                mask_b: [mask_feather as f32, border_width as f32, 0.0, 0.0],
                border_color: [border_color[0], border_color[1], border_color[2], 1.0],
                matte: [
                    if matte.is_some() { 1.0 } else { 0.0 },
                    layer.matte_softness as f32,
                    layer_width as f32,
                    layer_height as f32,
                ],
                yuv: [
                    if texture.nv12.is_some() { 1.0 } else { 0.0 },
                    0.0,
                    0.0,
                    0.0,
                ],
                background_blur: [
                    if matte.is_some() && layer.background_blur {
                        1.0
                    } else {
                        0.0
                    },
                    layer.background_blur_strength.clamp(0.0, 1.0) as f32,
                    0.0,
                    0.0,
                ],
                tilt: [
                    layer.tilt_x as f32,
                    layer.tilt_y as f32,
                    (layer.perspective * scale) as f32,
                    layer.tilt_z as f32,
                ],
            };

            while self.uniforms.len() <= index {
                self.uniforms.push(
                    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("ezdit-layer-uniform"),
                        contents: bytemuck::bytes_of(&LayerUniform::zeroed()),
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    }),
                );
                self.bind_groups.push(None);
            }
            let Some(buffer) = self.uniforms.get(index) else {
                continue;
            };
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(&uniform));

            let matte_view = matte.map_or(&self.blank_matte, |entry| &entry.view);
            let (color_view, y_view, uv_view) = match texture.nv12.as_ref() {
                Some(planes) => (&self.blank_rgba, &planes.y, &planes.uv),
                None => (&texture.view, &self.blank_matte, &self.blank_uv),
            };
            let texture_key = texture.id;
            let matte_key = matte.map_or(0, |entry| entry.id);
            let needs_rebuild = match self.bind_groups.get(index) {
                Some(Some(cached)) => cached.texture != texture_key || cached.matte != matte_key,
                _ => true,
            };
            if needs_rebuild {
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("ezdit-layer-bind-group"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: buffer.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::TextureView(color_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::TextureView(matte_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: wgpu::BindingResource::TextureView(y_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(uv_view),
                        },
                    ],
                });
                if let Some(slot) = self.bind_groups.get_mut(index) {
                    *slot = Some(CachedBind {
                        texture: texture_key,
                        matte: matte_key,
                        group,
                    });
                }
            }
            self.visible.push(index);
        }

        if self.visible.is_empty() {
            return;
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-layers-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        for index in &self.visible {
            if let Some(Some(cached)) = self.bind_groups.get(*index) {
                pass.set_bind_group(0, &cached.group, &[]);
                pass.draw(0..4, 0..1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_filter_partitions_webcam_layers() {
        let webcam = SceneLayer {
            is_webcam: true,
            ..SceneLayer::default()
        };
        let screen = SceneLayer::default();
        assert!(LayerFilter::All.matches(&webcam));
        assert!(LayerFilter::All.matches(&screen));
        assert!(LayerFilter::NonWebcam.matches(&screen));
        assert!(!LayerFilter::NonWebcam.matches(&webcam));
        assert!(LayerFilter::Webcam.matches(&webcam));
        assert!(!LayerFilter::Webcam.matches(&screen));
    }
}
