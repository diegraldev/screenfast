//! Zero-copy preview compositor.
//!
//! Rune presents the window on its own `wgpu` device. The old preview created a second device
//! (often the discrete GPU while Rune ran on the integrated one), read every composited frame
//! back to the CPU and uploaded it again: an 8 MB PCIe round trip per frame. This compositor
//! renders `ezdit_render::Compositor` straight onto Rune's device, into a texture sized to the
//! preview slot, and blits it inside Rune's own frame.
//!
//! The preview stage reserves a slot with [`PREVIEW_MARK`]; [`PreviewCompositor`] finds it in
//! `Frame::effect_slot`, renders the scene offscreen and draws a fullscreen triangle into the
//! slot's viewport. No readback, no second `wgpu::Device`, no cross-GPU copy.

use std::collections::HashMap;
use std::sync::Arc;

use ezdit_autoedit::{CameraState, ZoomPlan, camera_at};
use ezdit_core::Viewport;
use ezdit_media::MediaEngine;
use ezdit_model::Project;
use ezdit_render::{
    CaptionTheme, Compositor, OffscreenTarget, Overlays, RenderOptions, RenderTarget,
};
use ezdit_scene::{BuildSceneOptions, Camera, SceneBuilder, ZoomSpotlightSample};
use rune::compose::{Compositor as RuneCompositor, DeviceKey, Frame};
use rune::render::EffectSite;
use rune::wgpu;

use crate::app::App;
use crate::preview::render::{CombinedSource, zoom_plan};
use crate::preview::viewport::cap_for_playback;

/// `El::effect` tag of the preview stage's canvas slot.
pub const PREVIEW_MARK: u32 = 0xE2D1_0001;

/// One frame's inputs, compared to skip a redundant scene build while paused.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameSignature {
    project: usize,
    time_bits: u64,
    width: u32,
    height: u32,
    viewport: Option<[u64; 3]>,
}

/// Rune compositor that draws the editor preview with `ezdit-render`.
pub struct PreviewCompositor {
    device_key: Option<DeviceKey>,
    compositor: Option<Compositor>,
    scene: Option<SceneBuilder>,
    source: CombinedSource,
    target: Option<OffscreenTarget>,
    blit: Option<Blit>,
    bind_group: Option<wgpu::BindGroup>,
    zoom_plan: ZoomPlan,
    camera_state: CameraState,
    project_epoch: Option<usize>,
    signature: Option<FrameSignature>,
    size: (u32, u32),
    playing: bool,
    drew: bool,
}

impl PreviewCompositor {
    /// Creates an empty compositor; GPU resources are built on the first frame.
    #[must_use]
    pub fn new() -> Self {
        Self {
            device_key: None,
            compositor: None,
            scene: None,
            source: CombinedSource::default(),
            target: None,
            blit: None,
            bind_group: None,
            zoom_plan: ZoomPlan {
                segments: Vec::new(),
                keyframes: Vec::new(),
                duration: 0.0,
                cursor: Default::default(),
            },
            camera_state: CameraState::default(),
            project_epoch: None,
            signature: None,
            size: (0, 0),
            playing: false,
            drew: false,
        }
    }

    fn drop_gpu(&mut self) {
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.dispose();
        }
        self.compositor = None;
        self.scene = None;
        self.source.clear_frames();
        self.target = None;
        self.blit = None;
        self.bind_group = None;
        self.signature = None;
        self.size = (0, 0);
        self.device_key = None;
    }

    fn ensure_gpu(&mut self, f: &Frame<'_, App>) -> Result<(), String> {
        let key = f.device_key();
        if self.device_key == Some(key) && self.compositor.is_some() {
            return Ok(());
        }
        self.drop_gpu();
        self.compositor = Some(Compositor::new(f.device.clone(), f.queue.clone()));
        self.blit = Some(Blit::new(f.device));
        self.device_key = Some(key);
        Ok(())
    }

    fn ensure_target(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if self.size == (width, height) && self.target.is_some() && self.bind_group.is_some() {
            return Ok(());
        }
        let target = OffscreenTarget::new(device, width, height, wgpu::TextureFormat::Rgba8Unorm)
            .map_err(|error| error.to_string())?;
        let bind = self
            .blit
            .as_ref()
            .map(|blit| blit.bind(device, &target.view));
        self.target = Some(target);
        self.bind_group = bind;
        self.size = (width, height);
        self.signature = None;
        Ok(())
    }

    /// Renders one composited frame into the internal target.
    #[allow(clippy::too_many_arguments)]
    fn render_scene(
        &mut self,
        device: &wgpu::Device,
        project: &Arc<Project>,
        time: f64,
        pixels: [u32; 2],
        viewport: Option<Viewport>,
        engine: Option<Arc<MediaEngine>>,
    ) -> Result<(), String> {
        let (width, height) = (pixels[0].max(1), pixels[1].max(1));
        self.ensure_target(device, width, height)?;
        self.source.set_engine(engine);

        let epoch = Arc::as_ptr(project) as usize;
        match self.project_epoch {
            None => {
                self.source.reset_demo(project);
                self.zoom_plan = zoom_plan(project);
            }
            Some(previous) if previous != epoch => {
                self.source.update_demo(project);
                self.zoom_plan = zoom_plan(project);
            }
            Some(_) => {}
        }
        self.project_epoch = Some(epoch);

        let canvas_width = f64::from(project.canvas.width.max(1));
        let canvas_height = f64::from(project.canvas.height.max(1));
        let scale = f64::from(width) / canvas_width;
        let viewport = viewport.unwrap_or(Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            scale,
        });

        camera_at(&self.zoom_plan, time, &mut self.camera_state);
        let zoomed = self.camera_state.scale > 1.0001;
        let camera = zoomed.then_some(Camera {
            scale: self.camera_state.scale,
            center_x: self.camera_state.cx * canvas_width,
            center_y: self.camera_state.cy * canvas_height,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_scale: 0.0,
        });
        let spotlight =
            (self.camera_state.spotlight.intensity > 0.0).then_some(ZoomSpotlightSample {
                intensity: self.camera_state.spotlight.intensity,
                radius: self.camera_state.spotlight.radius,
                feather: self.camera_state.spotlight.feather,
            });
        let build_options = BuildSceneOptions {
            camera,
            use_keyframe_camera: !zoomed,
            spotlight,
        };
        let overlays = Overlays {
            captions: &project.captions,
            caption_theme: CaptionTheme::default(),
            keystrokes: project.keystrokes.as_deref().unwrap_or(&[]),
            keystroke_style: project.keystroke_style.as_ref(),
            blurs: project.blurs.as_deref().unwrap_or(&[]),
            canvas_width,
            canvas_height,
        };
        let options = RenderOptions {
            viewport: Some(viewport),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: project.canvas.fps.max(1.0),
            ..RenderOptions::default()
        };

        if self.scene.is_none() {
            self.scene = Some(SceneBuilder::new(
                project.canvas.width.max(1),
                project.canvas.height.max(1),
            ));
        }
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| "The preview scene builder is not ready.".to_string())?
            .build(project, time, &build_options);
        self.source.prepare_scene(scene);

        let compositor = self
            .compositor
            .as_mut()
            .ok_or_else(|| "The preview compositor is not ready.".to_string())?;
        let target = self
            .target
            .as_ref()
            .ok_or_else(|| "The preview target is not ready.".to_string())?;
        let render_target: RenderTarget<'_> = target.render_target();
        compositor
            .render(scene, &self.source, &options, &render_target)
            .map_err(|error| error.to_string())
    }
}

impl Default for PreviewCompositor {
    fn default() -> Self {
        Self::new()
    }
}

impl RuneCompositor<App> for PreviewCompositor {
    fn render(&mut self, f: &mut Frame<'_, App>) {
        // Copy the slot geometry out before borrowing app state mutably.
        let Some(rect) = f.effect_slot(PREVIEW_MARK).map(|slot| slot.rect) else {
            self.playing = f.rt.state.transport.is_playing();
            self.drew = false;
            f.draw_ui();
            return;
        };

        if let Err(error) = self.ensure_gpu(f) {
            f.rt.state.preview.status = Some(error);
            self.drew = false;
            f.draw_ui();
            return;
        }

        let clear = f.rt.clear_color();
        let (project, time, playing, viewport, engine) = {
            let app = &f.rt.state;
            let playing = app.transport.is_playing();
            let time = app.transport.time();
            let requested = [
                rect[2].round().max(16.0) as u32,
                rect[3].round().max(16.0) as u32,
            ];
            let pixels = if playing {
                cap_for_playback(requested)
            } else {
                requested
            };
            let viewport = app.preview.pixel_viewport(pixels);
            (
                app.store.project_arc(),
                time,
                playing,
                viewport,
                Some(Arc::clone(&app.media_engine)),
            )
        };
        self.playing = playing;

        let signature = FrameSignature {
            project: Arc::as_ptr(&project) as usize,
            time_bits: time.to_bits(),
            width: rect[2].round().max(16.0) as u32,
            height: rect[3].round().max(16.0) as u32,
            viewport: viewport.map(|v| {
                [
                    v.offset_x.to_bits(),
                    v.offset_y.to_bits(),
                    v.scale.to_bits(),
                ]
            }),
        };
        let pixels = if signature.width > 0 {
            [signature.width, signature.height]
        } else {
            [16, 9]
        };
        let render_pixels = if playing {
            cap_for_playback(pixels)
        } else {
            pixels
        };

        if self.signature != Some(signature) || self.target.is_none() {
            if let Err(error) =
                self.render_scene(f.device, &project, time, render_pixels, viewport, engine)
            {
                f.rt.state.preview.status = Some(error);
                self.signature = None;
                self.drew = false;
                f.draw_ui();
                return;
            }
            self.signature = Some(signature);
        }
        if f.rt.state.preview.status.is_some() {
            f.rt.state.preview.status = None;
        }

        // Build the blit pipeline for the frame's target and Rune's isolated-layer format.
        if let Some(blit) = self.blit.as_mut() {
            blit.ensure_pipeline(f.device, f.format);
            blit.ensure_pipeline(f.device, wgpu::TextureFormat::Rgba16Float);
        }
        let target_view = self.target.as_ref().map(|target| &target.view);
        let blit = self.blit.as_ref();
        let bind = self.bind_group.as_ref();
        let frame_format = f.format;

        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(
            f.device,
            f.queue,
            &mut f.rt.text.atlas,
            &f.rt.instances,
            f.size,
        );
        let mut drew = false;
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            if site.mark != PREVIEW_MARK {
                return;
            }
            let (Some(blit), Some(bind), Some(target_view)) = (blit, bind, target_view) else {
                return;
            };
            let format = if site.in_layer {
                wgpu::TextureFormat::Rgba16Float
            } else {
                frame_format
            };
            blit.draw(pass, site, bind, target_view, format);
            drew = true;
        });
        self.drew = drew;
    }

    fn release_gpu(&mut self) {
        self.drop_gpu();
    }

    fn animating(&self) -> bool {
        self.playing
    }

    fn draws_own(&self) -> bool {
        self.drew
    }
}

/// Fullscreen blit used to put the offscreen preview into Rune's slot.
struct Blit {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    module: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
}

impl Blit {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-preview-blit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("preview_blit.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-preview-blit-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-preview-blit-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            layout,
            sampler,
            module,
            pipelines: HashMap::new(),
        }
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }
        let entry = if format.is_srgb() {
            "fs_srgb"
        } else {
            "fs_main"
        };
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-preview-blit-pipeline-layout"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-preview-blit-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.module,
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
                module: &self.module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.insert(format, pipeline);
    }

    fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ezdit-preview-blit-bind"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        site: &EffectSite<'_>,
        bind: &wgpu::BindGroup,
        _target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) {
        let Some(pipeline) = self.pipelines.get(&format) else {
            return;
        };
        let rect = site.instance.rect;
        pass.set_viewport(
            rect[0] - site.origin[0],
            rect[1] - site.origin[1],
            rect[2],
            rect[3],
            0.0,
            1.0,
        );
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
        pass.set_viewport(0.0, 0.0, site.size[0] as f32, site.size[1] as f32, 0.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_pipelines_build_for_the_frame_and_layer_formats() {
        let gpu = ezdit_render::GpuContext::new().expect("headless device");
        let mut blit = Blit::new(&gpu.device);
        blit.ensure_pipeline(&gpu.device, wgpu::TextureFormat::Bgra8Unorm);
        blit.ensure_pipeline(&gpu.device, wgpu::TextureFormat::Rgba16Float);
        assert_eq!(blit.pipelines.len(), 2);
    }
}
