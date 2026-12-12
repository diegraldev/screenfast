//! The wgpu compositor: one background pass, one draw call per visible layer and a present pass.
//!
//! Pass order: background → layers → fade-to-black → post (motion blur,
//! spotlight, Lens warp) → present, with cursor/captions/keystrokes/redactions
//! drawn over the post output. While the Lens warp or the spotlight is active,
//! webcam layers are held back from the layer draw and composited onto the
//! post output afterwards, so the warp/dimming only ever affects the
//! background and screen.

use crate::background::{BackgroundPass, BlurChain, BlurOutcome, blur_depth_for};
use crate::blur_pass::BlurPass;
use crate::caption_pass::CaptionPass;
use crate::cursor_pass::{CursorDrawInput, CursorPass};
use crate::fade::FadePass;
use crate::keystroke_pass::KeystrokePass;
use crate::layers::{LayerFilter, LayerPass};
use crate::post::{PostParams, PostPass};
use crate::targets::TargetSet;
use crate::texture::{MatteCache, TextureCache, TextureHandle};
use crate::{FrameSource, RenderError, RenderOptions, RenderTarget};
use ezdit_core::{Point, Viewport};
use ezdit_scene::blur::{BlurContext, write_blur_sample};
use ezdit_scene::math::MotionBlurSample;
use ezdit_scene::math::write_motion_blur_sample;
use ezdit_scene::{BlurSample, Scene, SceneLayer};
use tracing::warn;

/// Adaptive preview resolutions, from full quality down to half.
pub const RENDER_SCALES: [f64; 4] = [1.0, 0.85, 0.7, 0.55];

/// Compositor work above this leaves no room for the rest of a 16.6 ms frame.
const SLOW_FRAME_MS: f64 = 8.0;
/// Plenty of headroom; climb back toward full resolution.
const FAST_FRAME_MS: f64 = 4.0;

/// Steps one notch down when compositor work exceeds ~8 ms, one notch up below ~4 ms.
///
/// Invalid frame times snap back to full resolution. Callers keep an average and a cooldown so
/// the scale does not oscillate.
#[must_use]
pub fn next_render_scale(current: f64, average_frame_ms: f64) -> f64 {
    if !average_frame_ms.is_finite() {
        return 1.0;
    }
    let mut index = 0usize;
    let mut best = f64::INFINITY;
    for (candidate, scale) in RENDER_SCALES.iter().enumerate() {
        let distance = (scale - current).abs();
        if distance < best {
            best = distance;
            index = candidate;
        }
    }
    if average_frame_ms > SLOW_FRAME_MS {
        index = (index + 1).min(RENDER_SCALES.len() - 1);
    } else if average_frame_ms < FAST_FRAME_MS {
        index = index.saturating_sub(1);
    }
    RENDER_SCALES.get(index).copied().unwrap_or(1.0)
}

/// Whether webcam layers must be drawn after the post pass.
///
/// The Lens warp (barrel distortion, chromatic fringe, vignette) and the
/// spotlight dimming apply only to the background and screen/video layers;
/// webcam layers are composited afterwards, on top of the post output, with
/// no distortion and no dimming. The split only happens while the lens or
/// the spotlight is active and a webcam layer is actually present — every
/// other frame keeps the single-draw path byte-identical.
fn post_splits_webcam(lens_active: bool, spotlight_enabled: bool, layers: &[SceneLayer]) -> bool {
    (lens_active || spotlight_enabled) && layers.iter().any(|layer| layer.is_webcam)
}

struct PresentPass {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    module: wgpu::ShaderModule,
    pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    cached: Option<(usize, wgpu::BindGroup)>,
}

impl PresentPass {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-present"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/present.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-present-layout"),
            entries: &[
                crate::background::sampler_entry(0),
                crate::background::texture_entry(1),
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ezdit-present-sampler"),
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
            pipelines: Vec::new(),
            cached: None,
        }
    }

    fn pipeline_index(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> usize {
        if let Some(index) = self
            .pipelines
            .iter()
            .position(|(candidate, _)| *candidate == format)
        {
            return index;
        }
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-present-pipeline-layout"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-present-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.module,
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
                module: &self.module,
                entry_point: Some("fs_main"),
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
        let index = self.pipelines.len();
        self.pipelines.push((format, pipeline));
        index
    }
}

/// The wgpu compositor: one draw call per visible layer, textures uploaded only when they change.
pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    width: u32,
    height: u32,
    textures: TextureCache,
    mattes: MatteCache,
    targets: Option<TargetSet>,
    background: BackgroundPass,
    blur: BlurChain,
    layers: LayerPass,
    fade: FadePass,
    present: PresentPass,
    post: PostPass,
    cursor: CursorPass,
    captions: Option<CaptionPass>,
    keystrokes: Option<KeystrokePass>,
    blur_pass: Option<BlurPass>,
    cursor_input: CursorDrawInput,
    post_params: PostParams,
    motion_blur: MotionBlurSample,
    blur_sample: BlurSample,
    blur_context: BlurContext,
    layer_textures: Vec<Option<TextureHandle>>,
    layer_mattes: Vec<Option<crate::texture::MatteHandle>>,
}

impl Compositor {
    /// Creates a compositor for a device and queue.
    #[must_use]
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let background = BackgroundPass::new(&device);
        let blur = BlurChain::new(&device);
        let layers = LayerPass::new(&device);
        let fade = FadePass::new(&device);
        let present = PresentPass::new(&device);
        let post = PostPass::new(&device);
        let cursor = CursorPass::new(&device);
        Self {
            device,
            queue,
            width: 1920,
            height: 1080,
            textures: TextureCache::new(),
            mattes: MatteCache::new(),
            targets: None,
            background,
            blur,
            layers,
            fade,
            present,
            post,
            cursor,
            captions: None,
            keystrokes: None,
            blur_pass: None,
            cursor_input: CursorDrawInput::default(),
            post_params: PostParams::default(),
            motion_blur: MotionBlurSample::default(),
            blur_sample: BlurSample::default(),
            blur_context: BlurContext::default(),
            layer_textures: Vec::new(),
            layer_mattes: Vec::new(),
        }
    }

    /// Resizes the preview target.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidTarget { width, height });
        }
        if width != self.width || height != self.height {
            self.width = width;
            self.height = height;
            self.targets = None;
        }
        Ok(())
    }

    /// Returns the current preview size.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Borrows the device.
    #[must_use]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Borrows the queue.
    #[must_use]
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    fn ensure_targets(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        let needs_rebuild = self
            .targets
            .as_ref()
            .is_none_or(|targets| !targets.matches(width, height));
        if needs_rebuild {
            self.width = width;
            self.height = height;
            self.targets = Some(TargetSet::new(&self.device, width, height)?);
            // Views from the previous target set are gone; never reuse their bind groups.
            self.present.cached = None;
            self.blur.invalidate();
            self.post.invalidate();
            if let Some(pass) = self.blur_pass.as_mut() {
                pass.invalidate();
            }
        }
        Ok(())
    }

    /// Renders one scene into a target.
    ///
    /// The scene is composited at the target resolution, so preview and export share every pass.
    pub fn render(
        &mut self,
        scene: &Scene,
        frames: &dyn FrameSource,
        options: &RenderOptions<'_>,
        target: &RenderTarget<'_>,
    ) -> Result<(), RenderError> {
        if target.width == 0 || target.height == 0 {
            return Err(RenderError::InvalidTarget {
                width: target.width,
                height: target.height,
            });
        }
        ensure_supported_format(target.format)?;
        profiling::scope!("ezdit.frame");
        self.ensure_targets(target.width, target.height)?;
        let Some(targets) = self.targets.as_ref() else {
            return Err(RenderError::Setup {
                message: String::from("internal render targets were not created"),
            });
        };

        let layers = scene.active_layers();
        self.layer_textures.clear();
        self.layer_mattes.clear();
        {
            profiling::scope!("ezdit.textures");
            for layer in layers {
                let texture = self.textures.ensure(
                    &self.device,
                    &self.queue,
                    frames,
                    &layer.asset_id,
                    layer.source_time,
                );
                let matte = options
                    .matte_source
                    .filter(|_| layer.matte || layer.background_blur)
                    .and_then(|source| source.matte(&layer.id, layer.source_time))
                    .and_then(|frame| {
                        self.mattes
                            .ensure(&self.device, &self.queue, &layer.id, frame)
                    });
                self.layer_textures.push(texture);
                self.layer_mattes.push(matte);
            }
        }

        let background_texture = scene.background.asset_id.as_ref().and_then(|asset| {
            self.textures.ensure(
                &self.device,
                &self.queue,
                frames,
                asset,
                scene.background.source_time,
            )
        });
        // A solid fill is unchanged by blurring (identity), so only gradient and
        // media backgrounds pay for the blur pyramid.
        let blur_depth = if scene.background.kind == ezdit_model::BackgroundType::Color {
            0.0
        } else {
            blur_depth_for(scene.background.blur)
        };

        let viewport = options.viewport.unwrap_or(Viewport {
            offset_x: 0.0,
            offset_y: 0.0,
            scale: 1.0,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ezdit-frame"),
            });

        // Resolve the post parameters before drawing any layer: whether the
        // Lens warp or the spotlight is active decides if webcam layers are
        // split out and drawn after the post pass instead of being warped /
        // dimmed with the scene.
        write_motion_blur_sample(
            &mut self.motion_blur,
            &scene.camera,
            1.0 / options.fps.max(1.0),
            viewport.scale,
            viewport.scale,
            f64::from(target.width),
            f64::from(target.height),
            scene.motion_blur,
        );
        self.post_params
            .write_motion_blur(&self.motion_blur, target.width, target.height);
        self.post_params.write_spotlight(
            &scene.spotlight,
            viewport.offset_x,
            viewport.offset_y,
            viewport.scale,
        );
        self.post_params.write_lens(
            &scene.lens,
            viewport.offset_x,
            viewport.offset_y,
            viewport.scale,
        );
        let split_webcam = post_splits_webcam(
            self.post_params.lens_active(),
            self.post_params.spotlight_enabled,
            layers,
        );

        if blur_depth > 0.0 {
            profiling::scope!("ezdit.background");
            let Some(first) = targets.blur.first() else {
                return Err(RenderError::Setup {
                    message: String::from("blur targets were not created"),
                });
            };
            self.background.draw(
                &self.device,
                &self.queue,
                &mut encoder,
                scene,
                background_texture.as_ref(),
                &first.view,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            match self.blur.run(
                &self.device,
                &self.queue,
                &mut encoder,
                &targets.blur,
                scene.background.blur,
                &targets.scene.view,
            ) {
                // Fractional depths blend straight into the scene target.
                BlurOutcome::WroteOutput => {}
                BlurOutcome::InTarget(index) => {
                    let Some(source) = targets.blur.get(index) else {
                        return Err(RenderError::Setup {
                            message: String::from("blur targets were not created"),
                        });
                    };
                    self.present.present(
                        &self.device,
                        &mut encoder,
                        &source.view,
                        &targets.scene.view,
                        target.format,
                    );
                }
            }
        } else {
            profiling::scope!("ezdit.background");
            self.background.draw(
                &self.device,
                &self.queue,
                &mut encoder,
                scene,
                background_texture.as_ref(),
                &targets.scene.view,
                wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            );
        }

        profiling::scope!("ezdit.layers");
        self.layers.draw(
            &self.device,
            &self.queue,
            &mut encoder,
            layers,
            &self.layer_textures,
            &self.layer_mattes,
            if split_webcam {
                LayerFilter::NonWebcam
            } else {
                LayerFilter::All
            },
            viewport,
            target.width,
            target.height,
            &targets.scene.view,
            wgpu::LoadOp::Load,
        );

        // Fade-to-black normally lands here, on the composited scene. When
        // the webcam is split out it is deferred until after the webcam draw
        // below so the fullscreen camera fades with the rest of the frame
        // (exactly once, over the final composite).
        if !split_webcam && scene.blackout > 0.001 {
            self.fade.draw(
                &self.queue,
                &mut encoder,
                &targets.scene.view,
                scene.blackout,
            );
        }

        // Post pass: camera motion blur, the zoom spotlight and the Lens
        // warp. It reads the composited scene without a flip so overlays
        // share its y-down pixel space.
        // Post/present diet: the post pass is an identity copy when neither motion blur nor
        // the spotlight is active, and the final present is a copy when the destination
        // format already matches the internal Rgba8Unorm overlay format. Pick the composite
        // destination so overlays land directly in the final target (or on the scene when no
        // copy is needed at all) and skip every copy that would only re-read what we wrote.
        let post_active = self.post_params.spotlight_enabled
            || self.post_params.lens_active()
            || (self.post_params.velocity_u * self.post_params.velocity_u
                + self.post_params.velocity_v * self.post_params.velocity_v)
                > 1e-12;
        let has_blur_blocks = options
            .overlays
            .is_some_and(|overlays| !overlays.blurs.is_empty());
        let format_matches = target.format == wgpu::TextureFormat::Rgba8Unorm;
        let mut present_at_end = true;
        let dest_view: &wgpu::TextureView = if post_active || has_blur_blocks {
            profiling::scope!("ezdit.post");
            if format_matches {
                self.post.draw(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &targets.scene.view,
                    target.view,
                    &self.post_params,
                );
                present_at_end = false;
                target.view
            } else {
                self.post.draw(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &targets.scene.view,
                    &targets.overlay.view,
                    &self.post_params,
                );
                &targets.overlay.view
            }
        } else {
            &targets.scene.view
        };

        // Webcam layers land on top of the post output, untouched by the Lens
        // warp and the spotlight dimming (and by the motion blur riding the
        // same pass), below the cursor and caption/keystroke overlays. The
        // deferred fade-to-black then covers the whole composite exactly once.
        if split_webcam {
            profiling::scope!("ezdit.webcam");
            self.layers.draw(
                &self.device,
                &self.queue,
                &mut encoder,
                layers,
                &self.layer_textures,
                &self.layer_mattes,
                LayerFilter::Webcam,
                viewport,
                target.width,
                target.height,
                dest_view,
                wgpu::LoadOp::Load,
            );
            if scene.blackout > 0.001 {
                self.fade
                    .draw(&self.queue, &mut encoder, dest_view, scene.blackout);
            }
        }

        // The cursor sits above the post pass but below captions and redactions.
        profiling::scope!("ezdit.cursor");
        if let Some(cursor) = options.cursor {
            self.cursor_input
                .write(scene, viewport, cursor, target.width, target.height);
            if self.cursor_input.visible(scene, cursor) {
                self.cursor.draw(
                    &self.queue,
                    &mut encoder,
                    &self.cursor_input,
                    dest_view,
                    wgpu::LoadOp::Load,
                );
            }
        }

        let resolution = [target.width as f32, target.height as f32];
        profiling::scope!("ezdit.overlays");
        if let Some(overlays) = options.overlays {
            let canvas_width = overlays.canvas_width.max(1.0);
            let canvas_height = overlays.canvas_height.max(1.0);
            let rect = [
                viewport.offset_x as f32,
                viewport.offset_y as f32,
                (canvas_width * viewport.scale) as f32,
                (canvas_height * viewport.scale) as f32,
            ];

            if options.captions && !overlays.captions.is_empty() {
                if self.captions.is_none() {
                    match CaptionPass::new(&self.device) {
                        Ok(pass) => self.captions = Some(pass),
                        Err(error) => warn!("{error}"),
                    }
                }
                if let Some(pass) = self.captions.as_mut() {
                    pass.draw(
                        &self.device,
                        &self.queue,
                        &mut encoder,
                        overlays.captions,
                        scene.time,
                        options.caption_scale,
                        &overlays.caption_theme,
                        canvas_width,
                        canvas_height,
                        rect,
                        resolution,
                        scene.blackout,
                        dest_view,
                        wgpu::LoadOp::Load,
                    );
                }
            }

            if options.keystrokes && !overlays.keystrokes.is_empty() {
                if self.keystrokes.is_none() {
                    match KeystrokePass::new(&self.device) {
                        Ok(pass) => self.keystrokes = Some(pass),
                        Err(error) => warn!("{error}"),
                    }
                }
                if let Some(pass) = self.keystrokes.as_mut() {
                    pass.draw(
                        &self.device,
                        &self.queue,
                        &mut encoder,
                        overlays.keystrokes,
                        overlays.keystroke_style,
                        scene.time,
                        options.keystroke_scale,
                        canvas_width,
                        canvas_height,
                        rect,
                        resolution,
                        scene.blackout,
                        dest_view,
                        wgpu::LoadOp::Load,
                    );
                }
            }

            if !overlays.blurs.is_empty() {
                self.blur_context.width = canvas_width;
                self.blur_context.height = canvas_height;
                self.blur_context.cursor =
                    options.cursor.map(|cursor| Point::new(cursor.x, cursor.y));
                self.blur_context.zoom_focus = Some(Point::new(
                    scene.camera.center_x / canvas_width,
                    scene.camera.center_y / canvas_height,
                ));
                if self.blur_pass.is_none() {
                    match BlurPass::new(&self.device) {
                        Ok(pass) => self.blur_pass = Some(pass),
                        Err(error) => warn!("{error}"),
                    }
                }
                for block in overlays.blurs.iter().take(ezdit_scene::MAX_BLUR_BLOCKS) {
                    write_blur_sample(&mut self.blur_sample, block, scene.time, &self.blur_context);
                    let Some(pass) = self.blur_pass.as_mut() else {
                        break;
                    };
                    if !pass.prepare(
                        &self.blur_sample,
                        viewport.offset_x,
                        viewport.offset_y,
                        viewport.scale,
                        target.width,
                        target.height,
                    ) {
                        continue;
                    }
                    // Redaction blocks sample the composite they blur: the
                    // pre-post scene normally, but the post-webcam composite
                    // when the webcam was split out after the post pass (the
                    // scene target then holds no webcam pixels to blur).
                    pass.draw(
                        &self.device,
                        &self.queue,
                        &mut encoder,
                        if split_webcam {
                            dest_view
                        } else {
                            &targets.scene.view
                        },
                        dest_view,
                        target.width,
                        target.height,
                        wgpu::LoadOp::Load,
                    );
                }
            }
        }

        // The final present converts the composite into the requested format. It is skipped
        // when the composite destination already is the target (format-matched fast path).
        profiling::scope!("ezdit.present");
        if present_at_end {
            self.present.present(
                &self.device,
                &mut encoder,
                dest_view,
                target.view,
                target.format,
            );
        }

        self.queue.submit(Some(encoder.finish()));
        profiling::finish_frame!();
        Ok(())
    }

    /// Releases GPU resources.
    pub fn dispose(&mut self) {
        self.targets = None;
        self.textures.clear();
        self.mattes.clear();
        self.layer_textures.clear();
        self.layer_mattes.clear();
        self.captions = None;
        self.keystrokes = None;
        self.blur_pass = None;
    }
}

impl PresentPass {
    #[allow(clippy::too_many_arguments)]
    fn present(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        target: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) {
        let index = self.pipeline_index(device, format);
        let Some(pipeline) = self
            .pipelines
            .get(index)
            .map(|(_, pipeline)| pipeline.clone())
        else {
            return;
        };
        let key = source as *const wgpu::TextureView as usize;
        let rebuild = self
            .cached
            .as_ref()
            .is_none_or(|(cached, _)| *cached != key);
        if rebuild {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-present-bind-group"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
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
            label: Some("ezdit-present-pass"),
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
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..4, 0..1);
    }
}

fn ensure_supported_format(format: wgpu::TextureFormat) -> Result<(), RenderError> {
    let supported = matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgba8UnormSrgb
            | wgpu::TextureFormat::Bgra8Unorm
            | wgpu::TextureFormat::Bgra8UnormSrgb
    );
    if supported {
        Ok(())
    } else {
        Err(RenderError::Setup {
            message: format!("render target format {format:?} is not supported"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_scale_holds_full_resolution_when_comfortable() {
        assert_eq!(next_render_scale(1.0, 5.0), 1.0);
        assert_eq!(next_render_scale(0.85, 5.0), 0.85);
        assert_eq!(next_render_scale(1.0, 6.0), 1.0);
    }

    #[test]
    fn adaptive_scale_steps_down_when_slow() {
        assert_eq!(next_render_scale(1.0, 24.0), 0.85);
        assert_eq!(next_render_scale(0.85, 24.0), 0.7);
        assert_eq!(next_render_scale(0.55, 40.0), 0.55);
    }

    #[test]
    fn adaptive_scale_steps_back_up() {
        assert_eq!(next_render_scale(0.7, 3.0), 0.85);
        assert_eq!(next_render_scale(0.85, 2.0), 1.0);
        assert_eq!(next_render_scale(1.0, 2.0), 1.0);
    }

    #[test]
    fn adaptive_scale_snaps_and_ignores_nan() {
        assert_eq!(next_render_scale(0.9, 5.0), 0.85);
        assert_eq!(next_render_scale(0.6, 5.0), 0.55);
        assert_eq!(next_render_scale(0.7, f64::NAN), 1.0);
    }

    #[test]
    fn post_splits_webcam_only_when_active_with_a_webcam_layer() {
        let webcam = SceneLayer {
            is_webcam: true,
            ..SceneLayer::default()
        };
        let screen = SceneLayer::default();
        // Lens active + webcam present: split so the webcam skips the warp.
        assert!(post_splits_webcam(
            true,
            false,
            &[screen.clone(), webcam.clone()]
        ));
        // Spotlight active + webcam present: split so the webcam is not dimmed.
        assert!(post_splits_webcam(
            false,
            true,
            &[screen.clone(), webcam.clone()]
        ));
        // Both active: still splits.
        assert!(post_splits_webcam(
            true,
            true,
            &[screen.clone(), webcam.clone()]
        ));
        // Neither active: the single-draw path is untouched.
        assert!(!post_splits_webcam(false, false, &[screen.clone(), webcam]));
        // Active but no webcam on screen: nothing to split out.
        assert!(!post_splits_webcam(
            true,
            false,
            std::slice::from_ref(&screen)
        ));
        assert!(!post_splits_webcam(false, true, &[screen]));
        assert!(!post_splits_webcam(true, true, &[]));
    }

    #[test]
    fn scales_are_ordered_and_inside_unit_interval() {
        assert!(RENDER_SCALES.windows(2).all(|pair| pair[0] > pair[1]));
        assert!(
            RENDER_SCALES
                .iter()
                .all(|scale| *scale > 0.0 && *scale <= 1.0)
        );
    }
}
