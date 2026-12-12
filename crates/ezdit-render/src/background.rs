//! Background passes: solid, gradients, six animated presets and image/video cover, plus the
//! dual-Kawase blur chain used for blurred media backgrounds.

use crate::targets::OffscreenTarget;
use crate::texture::TextureHandle;
use ezdit_scene::Scene;
use ezdit_scene::layout::UvRect;
use wgpu::util::DeviceExt;

/// Deepest blur-pyramid depth (down/up iterations) at a blur of 100.
pub(crate) const MAX_BLUR_DEPTH: f64 = 3.0;

/// Index of the sharp half-resolution source target in the blur pyramid.
const BLUR_SOURCE: usize = 0;
/// Index of the second half-resolution target holding the shallower blend result.
const BLUR_ALT: usize = 4;
/// Number of pyramid targets the chain needs.
const BLUR_TARGET_COUNT: usize = 5;

/// Continuous blur depth for a 0..100 background blur, in `0.0..=MAX_BLUR_DEPTH`.
///
/// The fractional part is honoured by blending the two surrounding integer-depth
/// results, so every slider step changes the picture; 0 means no blur pass.
#[must_use]
pub(crate) fn blur_depth_for(blur: f64) -> f64 {
    if blur.is_nan() || blur <= 0.5 {
        return 0.0;
    }
    blur.clamp(0.0, 100.0) / 100.0 * MAX_BLUR_DEPTH
}

fn finite_or(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

/// Where a blur-chain run left its result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlurOutcome {
    /// Still in pyramid target at this index; the caller presents it.
    InTarget(usize),
    /// Written straight into the caller's output view by the blend pass.
    WroteOutput,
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
    /// Zoom parallax: xy = counter-pan UV offset, z = plane scale (`1` = identity).
    parallax: [f32; 4],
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
                parallax: [0.0, 0.0, 1.0, 0.0],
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
            // Identity (0 offset, scale 1) for a flat zoom: the shader's parallax
            // transform is then a bit-exact pass-through.
            parallax: [
                finite_or(background.parallax_x, 0.0) as f32,
                finite_or(background.parallax_y, 0.0) as f32,
                finite_or(background.parallax_scale, 1.0).max(0.05) as f32,
                background.blur_boost.clamp(0.0, 1.0) as f32,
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
    blend: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    blend_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// One uniform buffer per pass invocation, so queued writes never clobber a
    /// sibling pass recorded earlier in the same command buffer.
    uniforms_down: Vec<wgpu::Buffer>,
    uniforms_up: Vec<wgpu::Buffer>,
    uniform_blend: wgpu::Buffer,
    /// Bind groups cached per invocation slot (sources are the fixed pyramid
    /// targets); rebuilt only after [`BlurChain::invalidate`], never per frame.
    down_groups: Vec<Option<wgpu::BindGroup>>,
    up_groups: Vec<Option<wgpu::BindGroup>>,
    blend_groups: [Option<wgpu::BindGroup>; 2],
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
        let blend_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-blur-blend-layout"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                texture_entry(2),
                texture_entry(3),
            ],
        });
        let make =
            |layout: &wgpu::BindGroupLayout, vertex_entry: &str, entry: &str, label: &str| {
                let pipeline_layout =
                    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("ezdit-blur-pipeline-layout"),
                        bind_group_layouts: &[Some(layout)],
                        immediate_size: 0,
                    });
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some(vertex_entry),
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
        let downsample = make(&layout, "vs_main", "fs_downsample", "ezdit-blur-downsample");
        let upsample = make(&layout, "vs_main", "fs_upsample", "ezdit-blur-upsample");
        let blend = make(
            &blend_layout,
            "vs_main_flip",
            "fs_blend",
            "ezdit-blur-blend",
        );
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-blur-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let make_uniform = |label: String| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(&label),
                contents: bytemuck::bytes_of(&[0.0f32; 4]),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            })
        };
        let depth = MAX_BLUR_DEPTH as usize;
        let uniforms_down: Vec<wgpu::Buffer> = (0..depth)
            .map(|level| make_uniform(format!("ezdit-blur-uniform-down-{level}")))
            .collect();
        let uniforms_up: Vec<wgpu::Buffer> = (0..depth)
            .map(|level| make_uniform(format!("ezdit-blur-uniform-up-{level}")))
            .collect();
        let uniform_blend = make_uniform(String::from("ezdit-blur-uniform-blend"));
        Self {
            downsample,
            upsample,
            blend,
            layout,
            blend_layout,
            sampler,
            uniforms_down,
            uniforms_up,
            uniform_blend,
            down_groups: vec![None; depth],
            up_groups: vec![None; depth],
            blend_groups: [None, None],
        }
    }

    /// Drops cached bind groups; call when the pyramid targets are recreated.
    pub(crate) fn invalidate(&mut self) {
        self.down_groups.fill(None);
        self.up_groups.fill(None);
        self.blend_groups = [None, None];
    }

    /// Runs the chain over `targets`, whose source entry already holds the background.
    ///
    /// Integer depths blur straight into the source target; fractional depths blend
    /// the two surrounding integer results into `output` so the strength tracks the
    /// slider continuously.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &[OffscreenTarget],
        blur: f64,
        output: &wgpu::TextureView,
    ) -> BlurOutcome {
        let depth = blur_depth_for(blur);
        if depth <= 0.0 || targets.len() < BLUR_TARGET_COUNT {
            return BlurOutcome::InTarget(BLUR_SOURCE);
        }
        let floor = depth.floor() as usize;
        let frac = (depth - floor as f64) as f32;
        if frac < 1e-6 {
            self.pyramid(device, queue, encoder, targets, floor, BLUR_SOURCE);
            return BlurOutcome::InTarget(BLUR_SOURCE);
        }
        if floor == 0 {
            self.pyramid(device, queue, encoder, targets, 1, BLUR_ALT);
            self.blend(device, queue, encoder, targets, 0, frac, output);
            return BlurOutcome::WroteOutput;
        }
        self.pyramid(device, queue, encoder, targets, floor, BLUR_ALT);
        self.pyramid(device, queue, encoder, targets, floor + 1, BLUR_SOURCE);
        self.blend(device, queue, encoder, targets, 1, frac, output);
        BlurOutcome::WroteOutput
    }

    /// One full down/up pyramid blur of `depth` iterations into target `out`;
    /// the sharp source stays readable until the final upsample writes it.
    fn pyramid(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &[OffscreenTarget],
        depth: usize,
        out: usize,
    ) {
        for from in 0..depth {
            let (Some(source), Some(target)) = (targets.get(from), targets.get(from + 1)) else {
                return;
            };
            let uniform = texel_uniform(source);
            if let Some(buffer) = self.uniforms_down.get(from) {
                queue.write_buffer(buffer, 0, bytemuck::bytes_of(&uniform));
            }
            if let Some(group) = self.down_group(device, from, &source.view) {
                let pipeline = &self.downsample;
                let view = &target.view;
                Self::draw(encoder, view, pipeline, &group);
            }
        }
        for from in (2..=depth).rev() {
            let (Some(source), Some(target)) = (targets.get(from), targets.get(from - 1)) else {
                return;
            };
            let uniform = texel_uniform(source);
            if let Some(buffer) = self.uniforms_up.get(from - 1) {
                queue.write_buffer(buffer, 0, bytemuck::bytes_of(&uniform));
            }
            if let Some(group) = self.up_group(device, from - 1, &source.view) {
                let pipeline = &self.upsample;
                let view = &target.view;
                Self::draw(encoder, view, pipeline, &group);
            }
        }
        if depth == 0 {
            return;
        }
        let (Some(source), Some(target)) = (targets.get(1), targets.get(out)) else {
            return;
        };
        let uniform = texel_uniform(source);
        if let Some(buffer) = self.uniforms_up.first() {
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(&uniform));
        }
        if let Some(group) = self.up_group(device, 0, &source.view) {
            let pipeline = &self.upsample;
            let view = &target.view;
            Self::draw(encoder, view, pipeline, &group);
        }
    }

    /// Blends the two half-resolution results into `output`. Variant 0 mixes the
    /// sharp source with the depth-1 result; variant 1 mixes the floor-depth
    /// result (alt target) with the ceil-depth result (source target).
    #[allow(clippy::too_many_arguments)]
    fn blend(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &[OffscreenTarget],
        variant: usize,
        frac: f32,
        output: &wgpu::TextureView,
    ) {
        let (Some(first), Some(second)) = (
            targets.get(if variant == 0 { BLUR_SOURCE } else { BLUR_ALT }),
            targets.get(if variant == 0 { BLUR_ALT } else { BLUR_SOURCE }),
        ) else {
            return;
        };
        queue.write_buffer(
            &self.uniform_blend,
            0,
            bytemuck::bytes_of(&[0.0, 0.0, frac.clamp(0.0, 1.0), 0.0]),
        );
        if self.blend_groups.get(variant).is_none_or(Option::is_none) {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-blur-blend-group"),
                layout: &self.blend_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniform_blend.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&first.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&second.view),
                    },
                ],
            });
            if let Some(slot) = self.blend_groups.get_mut(variant) {
                *slot = Some(group);
            }
        }
        if let Some(Some(group)) = self.blend_groups.get(variant) {
            let pipeline = &self.blend;
            Self::draw(encoder, output, pipeline, group);
        }
    }

    fn down_group(
        &mut self,
        device: &wgpu::Device,
        from: usize,
        view: &wgpu::TextureView,
    ) -> Option<wgpu::BindGroup> {
        if self.down_groups.get(from).is_none_or(Option::is_none) {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-blur-group-down"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniforms_down.get(from)?.as_entire_binding(),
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
            });
            *self.down_groups.get_mut(from)? = Some(group);
        }
        self.down_groups.get(from).and_then(Option::as_ref).cloned()
    }

    fn up_group(
        &mut self,
        device: &wgpu::Device,
        from: usize,
        view: &wgpu::TextureView,
    ) -> Option<wgpu::BindGroup> {
        if self.up_groups.get(from).is_none_or(Option::is_none) {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-blur-group-up"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.uniforms_up.get(from)?.as_entire_binding(),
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
            });
            *self.up_groups.get_mut(from)? = Some(group);
        }
        self.up_groups.get(from).and_then(Option::as_ref).cloned()
    }

    fn draw(
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        pipeline: &wgpu::RenderPipeline,
        bind_group: &wgpu::BindGroup,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-blur-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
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

fn texel_uniform(source: &OffscreenTarget) -> [f32; 4] {
    [
        1.0 / source.width.max(1) as f32,
        1.0 / source.height.max(1) as f32,
        0.0,
        0.0,
    ]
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
    fn blur_depth_is_continuous_and_clamped() {
        assert_eq!(blur_depth_for(0.0), 0.0);
        assert_eq!(blur_depth_for(0.5), 0.0);
        assert_eq!(blur_depth_for(f64::NAN), 0.0);
        // Fractional depths between integer pyramid depths must exist so the
        // slider visibly responds across its whole range.
        assert!((blur_depth_for(10.0) - 0.3).abs() < 1e-12);
        assert!((blur_depth_for(50.0) - 1.5).abs() < 1e-12);
        assert_eq!(blur_depth_for(100.0), MAX_BLUR_DEPTH);
        assert_eq!(blur_depth_for(500.0), MAX_BLUR_DEPTH);
        let mut previous = blur_depth_for(0.0);
        for blur in 1..=100 {
            let depth = blur_depth_for(f64::from(blur));
            assert!(depth > previous, "depth must grow with blur at {blur}");
            previous = depth;
        }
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
