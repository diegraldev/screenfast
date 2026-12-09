//! Background passes: solid, gradients, six animated presets and image/video cover, plus the
//! dual-Kawase blur chain used for blurred media backgrounds.

use crate::targets::OffscreenTarget;
use crate::texture::TextureHandle;
use ezdit_scene::Scene;
use ezdit_scene::layout::UvRect;
use wgpu::util::DeviceExt;

/// Maximum number of dual-Kawase levels.
pub(crate) const MAX_BLUR_LEVELS: usize = 3;

/// Number of dual-Kawase levels for a 0..100 background blur; 0 means no blur pass.
#[must_use]
pub(crate) fn blur_levels_for(blur: f64) -> usize {
    if blur.is_nan() || blur <= 0.5 {
        return 0;
    }
    let strength = blur.clamp(0.0, 100.0) / 100.0;
    ((strength * MAX_BLUR_LEVELS as f64).round() as usize).clamp(1, MAX_BLUR_LEVELS)
}

/// Parses a CSS hex colour (`#rgb` or `#rrggbb`) into linear-ish 0..1 RGB.
///
/// Invalid input returns black, matching the web compositor.
#[must_use]
pub(crate) fn hex_to_rgb(hex: &str) -> [f32; 3] {
    let clean = hex.trim().trim_start_matches('#');
    let full: String = if clean.len() == 3 {
        clean
            .chars()
            .flat_map(|character| [character, character])
            .collect()
    } else {
        let mut padded = String::from(clean);
        while padded.len() < 6 {
            padded.push('0');
        }
        padded.chars().take(6).collect()
    };
    let Ok(value) = u32::from_str_radix(&full, 16) else {
        return [0.0; 3];
    };
    [
        ((value >> 16) & 0xff) as f32 / 255.0,
        ((value >> 8) & 0xff) as f32 / 255.0,
        (value & 0xff) as f32 / 255.0,
    ]
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct BackgroundUniform {
    from: [f32; 4],
    to: [f32; 4],
    params: [f32; 4],
    uv_rect: [f32; 4],
    /// x = 1 when the media texture is NV12 and must be converted in-shader.
    yuv: [f32; 4],
}

/// The background pipeline and its cached bind groups.
pub(crate) struct BackgroundPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
    /// 1×1 opaque white texture used by solid and gradient backgrounds.
    blank: wgpu::TextureView,
    cached: Option<(u64, wgpu::BindGroup)>,
}

impl BackgroundPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-background"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/background.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-background-layout"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                texture_entry(2),
                texture_entry(3),
                texture_entry(4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-background-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-background-pipeline"),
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
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ezdit-background-uniform"),
            contents: bytemuck::bytes_of(&BackgroundUniform {
                from: [0.0; 4],
                to: [0.0; 4],
                params: [0.0; 4],
                uv_rect: [0.0, 0.0, 1.0, 1.0],
                yuv: [0.0; 4],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-background-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let blank_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ezdit-background-blank"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let blank = blank_texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            pipeline,
            layout,
            uniform,
            sampler,
            blank,
            cached: None,
        }
    }

    /// Draws the scene background into `target`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        scene: &Scene,
        texture: Option<&TextureHandle>,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        let background = &scene.background;
        let media = texture.filter(|_| {
            matches!(
                background.kind,
                ezdit_model::BackgroundType::Image | ezdit_model::BackgroundType::Video
            )
        });
        let kind = if media.is_some() {
            2.0
        } else if background.kind == ezdit_model::BackgroundType::Color {
            0.0
        } else {
            1.0
        };
        let from = hex_to_rgb(&background.from);
        let to = hex_to_rgb(&background.to);
        let uv = media.map_or(
            UvRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            |entry| {
                ezdit_scene::layout::fit_cover_uv(
                    f64::from(entry.width),
                    f64::from(entry.height),
                    f64::from(scene.width),
                    f64::from(scene.height),
                    None,
                )
            },
        );
        let uniform = BackgroundUniform {
            from: [from[0], from[1], from[2], kind],
            to: [to[0], to[1], to[2], 0.0],
            params: [
                background.angle as f32,
                scene.time as f32,
                background.preset as f32,
                if background.radial { 1.0 } else { 0.0 },
            ],
            uv_rect: [uv.x as f32, uv.y as f32, uv.width as f32, uv.height as f32],
            yuv: [
                if media.is_some_and(|entry| entry.nv12.is_some()) {
                    1.0
                } else {
                    0.0
                },
                0.0,
                0.0,
                0.0,
            ],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));

        let (view, y_view, uv_view) = match media.and_then(|entry| entry.nv12.as_ref()) {
            Some(planes) => (&self.blank, &planes.y, &planes.uv),
            None => (
                media.map_or(&self.blank, |entry| &entry.view),
                &self.blank,
                &self.blank,
            ),
        };
        let key = media.map_or(0, |entry| entry.id);
        let rebuild = self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| *cached != key);
        if rebuild {
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-background-bind-group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(y_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(uv_view),
                    },
                ],
            });
            self.cached = Some((key, bind_group));
        }
        let Some((_, bind_group)) = self.cached.as_ref() else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-background-pass"),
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
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

/// The dual-Kawase downsample/upsample chain.
pub(crate) struct BlurChain {
    downsample: wgpu::RenderPipeline,
    upsample: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: Vec<wgpu::Buffer>,
}

impl BlurChain {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-blur"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/blur.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-blur-layout"),
            entries: &[uniform_entry(0), sampler_entry(1), texture_entry(2)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-blur-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |entry: &str, label: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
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
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let downsample = make("fs_downsample", "ezdit-blur-downsample");
        let upsample = make("fs_upsample", "ezdit-blur-upsample");
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-blur-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut uniforms = Vec::with_capacity(MAX_BLUR_LEVELS);
        for level in 0..MAX_BLUR_LEVELS {
            uniforms.push(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(&format!("ezdit-blur-uniform-{level}")),
                    contents: bytemuck::bytes_of(&[0.0f32; 4]),
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                }),
            );
        }
        Self {
            downsample,
            upsample,
            layout,
            sampler,
            uniforms,
        }
    }

    /// Runs the chain over `targets`, whose first entry already holds the background.
    pub(crate) fn run(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &[OffscreenTarget],
        levels: usize,
    ) {
        let count = levels.min(targets.len()).min(self.uniforms.len());
        for level in 1..count {
            let Some(source) = targets.get(level - 1) else {
                continue;
            };
            let Some(target) = targets.get(level) else {
                continue;
            };
            let uniform = [
                1.0 / source.width as f32,
                1.0 / source.height as f32,
                0.0,
                0.0,
            ];
            queue.write_buffer(&self.uniforms[level], 0, bytemuck::bytes_of(&uniform));
            let bind_group = self.bind_group(device, level, &source.view);
            self.draw(encoder, target, &self.downsample, &bind_group);
        }
        for level in (1..count).rev() {
            let Some(source) = targets.get(level) else {
                continue;
            };
            let Some(target) = targets.get(level - 1) else {
                continue;
            };
            let uniform = [
                1.0 / source.width as f32,
                1.0 / source.height as f32,
                0.0,
                0.0,
            ];
            queue.write_buffer(&self.uniforms[level], 0, bytemuck::bytes_of(&uniform));
            let bind_group = self.bind_group(device, level, &source.view);
            self.draw(encoder, target, &self.upsample, &bind_group);
        }
    }

    fn bind_group(
        &self,
        device: &wgpu::Device,
        level: usize,
        view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ezdit-blur-bind-group"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.get(level).map_or_else(
                        || self.uniforms[0].as_entire_binding(),
                        |buffer| buffer.as_entire_binding(),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(view),
                },
            ],
        })
    }

    fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &OffscreenTarget,
        pipeline: &wgpu::RenderPipeline,
        bind_group: &wgpu::BindGroup,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-blur-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.draw(0..4, 0..1);
    }
}

pub(crate) fn uniform_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

pub(crate) fn sampler_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

pub(crate) fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_levels_follow_strength() {
        assert_eq!(blur_levels_for(0.0), 0);
        assert_eq!(blur_levels_for(0.5), 0);
        assert_eq!(blur_levels_for(5.0), 1);
        assert_eq!(blur_levels_for(45.0), 1);
        assert_eq!(blur_levels_for(60.0), 2);
        assert_eq!(blur_levels_for(100.0), 3);
        assert_eq!(blur_levels_for(500.0), 3);
    }

    #[test]
    fn hex_colours_parse_like_css() {
        assert_eq!(hex_to_rgb("#ff0000"), [1.0, 0.0, 0.0]);
        assert_eq!(hex_to_rgb("00ff00"), [0.0, 1.0, 0.0]);
        assert_eq!(hex_to_rgb("#0f0"), [0.0, 1.0, 0.0]);
        assert_eq!(hex_to_rgb("#fff"), [1.0, 1.0, 1.0]);
        assert_eq!(hex_to_rgb("zzz"), [0.0, 0.0, 0.0]);
    }
}
