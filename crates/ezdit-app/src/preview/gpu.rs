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
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ezdit_autoedit::{
    CameraState, CursorOptions, CursorOverlay, CursorOverlayOptions, CursorOverlaySample,
    CursorPath, ZoomPlan, build_cursor_path, camera_at,
};
use ezdit_core::{AssetId, ClipId, TelemetryTrack, Viewport};
use ezdit_media::MediaEngine;
use ezdit_model::{Clip, ClipKind, CursorStyle, Project, timeline_to_source};
use ezdit_render::{
    CaptionTheme, Compositor, OffscreenTarget, Overlays, RenderOptions, RenderTarget,
};
use ezdit_scene::{BuildSceneOptions, Camera, RenderCursor, SceneBuilder, ZoomSpotlightSample};
use ezdit_storage::{BundlePaths, load_telemetry, parse_telemetry};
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

struct CachedCursorOverlay {
    asset_id: AssetId,
    style: CursorStyle,
    size: f64,
    overlay: CursorOverlay,
}

#[derive(Default)]
struct PreviewCursorState {
    telemetry: HashMap<AssetId, Option<TelemetryTrack>>,
    overlays: HashMap<ClipId, CachedCursorOverlay>,
}

impl PreviewCursorState {
    fn load_telemetry(
        &mut self,
        asset_id: &AssetId,
        project: &Project,
        engine: Option<&MediaEngine>,
    ) -> Option<&TelemetryTrack> {
        if !self.telemetry.contains_key(asset_id) {
            let loaded = find_telemetry(asset_id, project, engine);
            self.telemetry.insert(asset_id.clone(), loaded);
        }
        self.telemetry.get(asset_id).and_then(Option::as_ref)
    }

    fn clear(&mut self) {
        self.telemetry.clear();
        self.overlays.clear();
    }

    fn cursor_path_for_project(
        &mut self,
        project: &Project,
        engine: Option<&MediaEngine>,
    ) -> CursorPath {
        for track in &project.tracks {
            for clip in &track.clips {
                if clip.kind == ClipKind::Screen
                    && clip.effects.cursor
                    && let Some(asset_id) = clip.media_id.as_ref()
                    && let Some(telemetry) = self.load_telemetry(asset_id, project, engine)
                {
                    return build_cursor_path(telemetry, &CursorOptions::default());
                }
            }
        }
        CursorPath::default()
    }

    fn sample_for_project(
        &mut self,
        project: &Project,
        time: f64,
        engine: Option<&MediaEngine>,
    ) -> Option<RenderCursor> {
        let clip = active_screen_cursor_clip(project, time)?;
        let asset_id = clip.media_id.as_ref()?;
        let style = clip.effects.cursor_style.unwrap_or_default();
        let size = clip.effects.cursor_size.unwrap_or(1.0);

        let needs_rebuild = self.overlays.get(&clip.id).is_none_or(|cached| {
            &cached.asset_id != asset_id
                || cached.style != style
                || (cached.size - size).abs() > 1e-6
        });
        if needs_rebuild {
            let telemetry = self.load_telemetry(asset_id, project, engine)?.clone();
            let options = CursorOverlayOptions {
                style,
                size,
                clip_id: Some(clip.id.clone()),
                ..CursorOverlayOptions::default()
            };
            let overlay = CursorOverlay::new(&telemetry, &options);
            self.overlays.insert(
                clip.id.clone(),
                CachedCursorOverlay {
                    asset_id: asset_id.clone(),
                    style,
                    size,
                    overlay,
                },
            );
        }

        let source_time = timeline_to_source(clip, time);
        let cached = self.overlays.get_mut(&clip.id)?;
        let sample = cached.overlay.sample(source_time);
        Some(to_render_cursor(sample))
    }
}

fn active_screen_cursor_clip(project: &Project, time: f64) -> Option<&Clip> {
    project
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter())
        .find(|clip| {
            clip.kind == ClipKind::Screen
                && clip.effects.cursor
                && time >= clip.start
                && time < clip.start + clip.duration
        })
}

fn to_render_cursor(sample: &CursorOverlaySample) -> RenderCursor {
    RenderCursor {
        x: sample.x,
        y: sample.y,
        clip_id: sample.clip_id.clone(),
        force: false,
        visible: sample.visible,
        opacity: sample.opacity,
        style: sample.style,
        shape: sample.shape,
        size: sample.size,
        blur_active: sample.blur_active,
        blur_angle: sample.blur_angle,
        blur_strength: sample.blur_strength,
        blur_length: sample.blur_length,
        ripple_active: sample.ripple_active,
        ripple_x: sample.ripple_x,
        ripple_y: sample.ripple_y,
        ripple_progress: sample.ripple_progress,
        ripple_opacity: sample.ripple_opacity,
    }
}

fn find_telemetry(
    asset_id: &AssetId,
    project: &Project,
    engine: Option<&MediaEngine>,
) -> Option<TelemetryTrack> {
    let media_path = engine
        .and_then(|eng| eng.asset_path(asset_id))
        .or_else(|| {
            project
                .assets
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .find(|asset| &asset.id == asset_id)
                .and_then(|asset| asset.abs_path.as_ref().map(PathBuf::from))
        })?;

    load_telemetry_near_media(&media_path, asset_id)
}

fn load_telemetry_near_media(media_path: &Path, asset_id: &AssetId) -> Option<TelemetryTrack> {
    // Standard bundle layout: <bundle>/media/<file> -> <bundle>/telemetry/<assetId>.json
    if let Some(media_dir) = media_path.parent() {
        if let Some(bundle_root) = media_dir.parent()
            && let Ok(track) = load_telemetry(&BundlePaths::new(bundle_root), asset_id)
        {
            return Some(track);
        }
        if let Ok(track) = load_telemetry(&BundlePaths::new(media_dir), asset_id) {
            return Some(track);
        }
        let sibling = media_dir.join(format!("{}.json", asset_id.as_str()));
        if sibling.is_file()
            && let Ok(bytes) = std::fs::read(&sibling)
            && let Ok(track) = parse_telemetry(&bytes)
        {
            return Some(track);
        }
    }
    None
}

/// Rune compositor that draws the editor preview with `ezdit-render`.
pub struct PreviewCompositor {
    device_key: Option<DeviceKey>,
    compositor: Option<Compositor>,
    scene: Option<SceneBuilder>,
    scene_size: (u32, u32),
    source: CombinedSource,
    target: Option<OffscreenTarget>,
    blit: Option<Blit>,
    bind_group: Option<wgpu::BindGroup>,
    zoom_plan: ZoomPlan,
    camera_state: CameraState,
    cursor_state: PreviewCursorState,
    project_epoch: Option<usize>,
    signature: Option<FrameSignature>,
    size: (u32, u32),
    playing: bool,
    pending_frames: bool,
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
            scene_size: (0, 0),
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
            cursor_state: PreviewCursorState::default(),
            project_epoch: None,
            signature: None,
            size: (0, 0),
            playing: false,
            pending_frames: false,
            drew: false,
        }
    }

    fn drop_gpu(&mut self) {
        if let Some(compositor) = self.compositor.as_mut() {
            compositor.dispose();
        }
        self.compositor = None;
        self.scene = None;
        self.scene_size = (0, 0);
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
        let engine_ref = engine.as_deref();

        let epoch = Arc::as_ptr(project) as usize;
        match self.project_epoch {
            None => {
                self.source.reset_demo(project);
                let mut plan = zoom_plan(project);
                plan.cursor = self
                    .cursor_state
                    .cursor_path_for_project(project, engine_ref);
                self.zoom_plan = plan;
            }
            Some(previous) if previous != epoch => {
                self.source.update_demo(project);
                self.cursor_state.overlays.clear();
                let mut plan = zoom_plan(project);
                plan.cursor = self
                    .cursor_state
                    .cursor_path_for_project(project, engine_ref);
                self.zoom_plan = plan;
            }
            Some(_) => {}
        }
        self.project_epoch = Some(epoch);

        let render_cursor = self
            .cursor_state
            .sample_for_project(project, time, engine_ref);
        self.source.set_engine(engine);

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
            cursor: render_cursor.as_ref(),
            captions: true,
            keystrokes: true,
            overlays: Some(&overlays),
            fps: project.canvas.fps.max(1.0),
            ..RenderOptions::default()
        };

        let builder_size = (project.canvas.width.max(1), project.canvas.height.max(1));
        if self.scene.is_none() || self.scene_size != builder_size {
            self.scene = Some(SceneBuilder::new(builder_size.0, builder_size.1));
            self.scene_size = builder_size;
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
        let (project, time, playing, render_pixels, viewport, engine) = {
            let app = &f.rt.state;
            let playing = app.transport.is_playing();
            let time = app.transport.time();
            let requested = [
                rect[2].round().max(16.0) as u32,
                rect[3].round().max(16.0) as u32,
            ];
            let render_pixels = if playing {
                cap_for_playback(requested)
            } else {
                requested
            };
            let viewport = app.preview.pixel_viewport(render_pixels);
            (
                app.store.project_arc(),
                time,
                playing,
                render_pixels,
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

        if self.signature != Some(signature) || self.target.is_none() || self.pending_frames {
            if let Err(error) =
                self.render_scene(f.device, &project, time, render_pixels, viewport, engine)
            {
                f.rt.state.preview.status = Some(error);
                self.signature = None;
                self.pending_frames = false;
                self.drew = false;
                f.draw_ui();
                return;
            }
            self.pending_frames = self.source.has_pending_frames();
            self.signature = if self.pending_frames {
                None
            } else {
                Some(signature)
            };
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
        self.cursor_state.clear();
        self.drop_gpu();
    }

    fn animating(&self) -> bool {
        self.playing || self.pending_frames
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

    #[test]
    fn custom_cursor_renders_visibly_in_preview_from_telemetry() {
        use ezdit_core::{TelemetryEvent, TelemetrySource};
        use ezdit_model::{Clip, ClipEffects, ProjectId, Track, TrackId, TrackKind, Transform};
        use ezdit_render::TargetReader;

        let dir = tempfile::tempdir().expect("tempdir");
        let bundle = ezdit_storage::BundlePaths::new(dir.path());
        std::fs::create_dir_all(bundle.media_dir()).expect("media dir");

        let asset_id = AssetId::from("rec-1");
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events.push(TelemetryEvent::Move {
            t: 0.0,
            x: 0.5,
            y: 0.5,
        });
        track.events.push(TelemetryEvent::Move {
            t: 1.0,
            x: 0.5,
            y: 0.5,
        });
        ezdit_storage::save_telemetry(&bundle, &asset_id, &track).expect("save telemetry");

        let media_file = bundle.media_dir().join("rec-1.mp4");
        std::fs::write(&media_file, b"").expect("placeholder media");

        let mut project = Project::blank(ProjectId::from("cursor-preview"), "Cursor preview");
        project.background.kind = ezdit_model::BackgroundType::Color;
        project.background.from = "#102030".to_string();
        project.assets = Some(vec![ezdit_model::ProjectAsset {
            id: asset_id.clone(),
            name: "rec-1.mp4".to_string(),
            rel_path: Some("media/rec-1.mp4".to_string()),
            abs_path: Some(media_file.display().to_string()),
            fingerprint: String::new(),
            metadata: ezdit_model::AssetMetadata::image(1920, 1080, "video/mp4"),
            extra: Default::default(),
        }]);
        project.tracks = vec![Track {
            id: TrackId::from("track-screen"),
            kind: TrackKind::Video,
            name: "Screen".to_string(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("clip-screen"),
                name: "Screen".to_string(),
                kind: ClipKind::Screen,
                start: 0.0,
                duration: 2.0,
                source_in: 0.0,
                media_id: Some(asset_id),
                transform: Transform {
                    x: 0.0,
                    y: 0.0,
                    width: 1920.0,
                    height: 1080.0,
                    ..Transform::default()
                },
                keyframes: Default::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: ClipEffects {
                    cursor: true,
                    cursor_style: Some(CursorStyle::Precise),
                    cursor_size: Some(2.0),
                    ..ClipEffects::default()
                },
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Default::default(),
            }],
            extra: Default::default(),
        }];

        let gpu = match ezdit_render::GpuContext::new() {
            Ok(gpu) => gpu,
            Err(_) => ezdit_render::GpuContext::new_software().expect("software gpu"),
        };
        let (device, queue) = gpu.parts();

        let render_with_cursor = |cursor_on: bool| -> Vec<u8> {
            let mut p = project.clone();
            p.tracks[0].clips[0].effects.cursor = cursor_on;
            let p = Arc::new(p);
            let mut preview = PreviewCompositor::new();
            preview.compositor = Some(Compositor::new(device.clone(), queue.clone()));
            preview
                .render_scene(&device, &p, 0.5, [640, 360], None, None)
                .expect("render preview scene");
            let target = preview.target.as_ref().expect("target");
            let mut reader = TargetReader::new(&device, target).expect("reader");
            reader.read(&device, &queue, target)
        };

        let without_cursor = render_with_cursor(false);
        let with_cursor = render_with_cursor(true);
        let diff_pixels = without_cursor
            .as_chunks::<4>()
            .0
            .iter()
            .zip(with_cursor.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_pixels > 20,
            "expected custom cursor to render visibly in preview (diff_pixels={diff_pixels})"
        );
    }
}
