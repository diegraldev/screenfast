//! Post pass: camera motion blur and the zoom spotlight, ported from `POST_FRAGMENT`.
//!
//! The pass runs after the scene has been composited and before the cursor, captions, keystrokes
//! and redaction blocks. It samples the scene texture without a vertical flip, so the overlay
//! passes share the scene's y-down pixel space; the final present pass performs the single flip
//! the compositor has always applied.

use ezdit_scene::math::MotionBlurSample;
use ezdit_scene::{SceneLens, SceneSpotlight};
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PostUniform {
    velocity: [f32; 4],
    spotlight: [f32; 4],
    meta: [f32; 4],
    /// Lens: barrel distortion, vignette strength, centre x/y in device px.
    lens: [f32; 4],
}

impl Default for PostUniform {
    fn default() -> Self {
        Self {
            velocity: [0.0; 4],
            spotlight: [0.0; 4],
            meta: [0.0; 4],
            lens: [0.0; 4],
        }
    }
}

/// Resolved post-pass parameters for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PostParams {
    /// Motion-blur UV offset across the shutter.
    pub velocity_u: f32,
    /// Motion-blur UV offset across the shutter.
    pub velocity_v: f32,
    /// Output width in device pixels.
    pub width: f32,
    /// Output height in device pixels.
    pub height: f32,
    /// Spotlight centre in device pixels.
    pub spotlight_x: f32,
    /// Spotlight centre in device pixels.
    pub spotlight_y: f32,
    /// Spotlight radius in device pixels.
    pub spotlight_radius: f32,
    /// Spotlight feather in device pixels.
    pub spotlight_feather: f32,
    /// Spotlight dim 0..1.
    pub spotlight_dim: f32,
    /// Whether the spotlight is active.
    pub spotlight_enabled: bool,
    /// Optical barrel distortion coefficient; `0` = straight.
    pub lens_distortion: f32,
    /// Soft focus vignette strength in `0..=1`.
    pub lens_vignette: f32,
    /// Lens centre in device pixels (near the zoom focus).
    pub lens_x: f32,
    /// Lens centre in device pixels.
    pub lens_y: f32,
}

impl PostParams {
    /// Writes the motion-blur part of the frame.
    pub fn write_motion_blur(&mut self, sample: &MotionBlurSample, width: u32, height: u32) {
        self.velocity_u = sample.u as f32;
        self.velocity_v = sample.v as f32;
        self.width = width as f32;
        self.height = height as f32;
    }

    /// Writes the spotlight part of the frame from scene geometry and the viewport.
    ///
    /// Mirrors `compositor.ts`: the enabled flag also gates a sub-pixel radius and a zero dim.
    pub fn write_spotlight(
        &mut self,
        spotlight: &SceneSpotlight,
        offset_x: f64,
        offset_y: f64,
        scale: f64,
    ) {
        let radius = spotlight.radius * scale;
        self.spotlight_x = (offset_x + spotlight.center_x * scale) as f32;
        self.spotlight_y = (offset_y + spotlight.center_y * scale) as f32;
        self.spotlight_radius = radius as f32;
        self.spotlight_feather = (spotlight.feather * scale) as f32;
        self.spotlight_dim = spotlight.dim.clamp(0.0, 1.0) as f32;
        self.spotlight_enabled = spotlight.enabled && spotlight.dim > 0.001 && radius > 0.5;
    }

    /// Writes the optical lens part of the frame from scene geometry and the viewport.
    ///
    /// Non-finite channels collapse to inactive, so a stray camera value can never
    /// warp the frame; at zero distortion/vignette the pass is a plain copy.
    pub fn write_lens(&mut self, lens: &SceneLens, offset_x: f64, offset_y: f64, scale: f64) {
        let distortion = if lens.distortion.is_finite() {
            lens.distortion.clamp(0.0, 0.5)
        } else {
            0.0
        };
        let vignette = if lens.vignette.is_finite() {
            lens.vignette.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.lens_distortion = distortion as f32;
        self.lens_vignette = vignette as f32;
        self.lens_x = (offset_x + lens.center_x * scale) as f32;
        self.lens_y = (offset_y + lens.center_y * scale) as f32;
    }

    /// `true` when the lens warp would change any pixel.
    #[must_use]
    pub fn lens_active(&self) -> bool {
        self.lens_distortion.abs() > 0.001 || self.lens_vignette > 0.001
    }

    fn uniform(&self) -> PostUniform {
        PostUniform {
            velocity: [self.velocity_u, self.velocity_v, self.width, self.height],
            spotlight: [
                self.spotlight_x,
                self.spotlight_y,
                self.spotlight_radius,
                self.spotlight_feather,
            ],
            meta: [
                self.spotlight_dim,
                if self.spotlight_enabled { 1.0 } else { 0.0 },
                0.0,
                0.0,
            ],
            lens: [
                self.lens_distortion,
                self.lens_vignette,
                self.lens_x,
                self.lens_y,
            ],
        }
    }
}

/// The post pipeline and its cached bind group.
pub(crate) struct PostPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform: wgpu::Buffer,
    cached: Option<(usize, wgpu::BindGroup)>,
}

impl PostPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-post"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/post.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-post-layout"),
            entries: &[
                crate::background::uniform_entry(0),
                crate::background::sampler_entry(1),
                crate::background::texture_entry(2),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-post-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-post-pipeline"),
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-post-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ezdit-post-uniform"),
            contents: bytemuck::bytes_of(&PostUniform::default()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        Self {
            pipeline,
            layout,
            sampler,
            uniform,
            cached: None,
        }
    }
    /// Drops the cached source bind group after the scene target is recreated.
    pub(crate) fn invalidate(&mut self) {
        self.cached = None;
    }

    /// Runs the post pass from the scene texture into the overlay target.
    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        target: &wgpu::TextureView,
        params: &PostParams,
    ) {
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&params.uniform()));
        let key = source as *const wgpu::TextureView as usize;
        if self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| *cached != key)
        {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-post-bind-group"),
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
                        resource: wgpu::BindingResource::TextureView(source),
                    },
                ],
            });
            self.cached = Some((key, group));
        }
        let Some((_, group)) = self.cached.as_ref() else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-post-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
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
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_requires_dim_radius_and_enabled() {
        let mut params = PostParams::default();
        let spotlight = SceneSpotlight {
            enabled: true,
            center_x: 960.0,
            center_y: 540.0,
            radius: 216.0,
            feather: 54.0,
            dim: 0.6,
        };
        params.write_spotlight(&spotlight, 0.0, 0.0, 1.0);
        assert!(params.spotlight_enabled);
        assert!((params.spotlight_x - 960.0).abs() < 1e-3);
        assert!((params.spotlight_radius - 216.0).abs() < 1e-3);

        let dim_off = SceneSpotlight {
            dim: 0.0,
            ..spotlight
        };
        params.write_spotlight(&dim_off, 0.0, 0.0, 1.0);
        assert!(!params.spotlight_enabled);
    }

    #[test]
    fn lens_distortion_is_distinct_and_inactive_at_zero() {
        let mut params = PostParams::default();
        assert!(!params.lens_active());
        params.write_lens(
            &SceneLens {
                distortion: 0.22,
                vignette: 0.55,
                center_x: 960.0,
                center_y: 540.0,
            },
            10.0,
            20.0,
            0.5,
        );
        assert!(params.lens_active());
        assert!((params.lens_distortion - 0.22).abs() < 1e-6);
        assert!((params.lens_vignette - 0.55).abs() < 1e-6);
        // Centre maps through the viewport like the spotlight centre.
        assert!((params.lens_x - 490.0).abs() < 1e-3);
        assert!((params.lens_y - 290.0).abs() < 1e-3);
        let uniform = params.uniform();
        assert!((uniform.lens[0] - 0.22).abs() < 1e-6);
        assert!((uniform.lens[1] - 0.55).abs() < 1e-6);

        // Non-finite channels collapse to inactive rather than warping the frame.
        params.write_lens(
            &SceneLens {
                distortion: f64::NAN,
                vignette: f64::INFINITY,
                center_x: 0.0,
                center_y: 0.0,
            },
            0.0,
            0.0,
            1.0,
        );
        assert!(!params.lens_active());
        assert_eq!(params.lens_distortion, 0.0);
        assert_eq!(params.lens_vignette, 0.0);
    }

    #[test]
    fn motion_blur_carries_uv_and_resolution() {
        let mut params = PostParams::default();
        params.write_motion_blur(
            &MotionBlurSample {
                u: 0.01,
                v: -0.02,
                strength: 0.5,
            },
            640,
            360,
        );
        assert!((params.velocity_u - 0.01).abs() < 1e-6);
        assert!((params.velocity_v + 0.02).abs() < 1e-6);
        assert_eq!(params.width, 640.0);
    }
}
