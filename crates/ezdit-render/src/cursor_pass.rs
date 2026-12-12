//! Procedural cursor overlay, ported from `cursorPass.ts` and `CURSOR_VERTEX`/`CURSOR_FRAGMENT`.
//!
//! The cursor is drawn after the post pass (so camera motion blur and the spotlight never smear
//! it) and before captions and redactions. Every style is an SDF in one fragment shader: a crisp
//! graphite arrow with a bone outline, a soft bone dot and a hollow bone outline. A click ripple
//! is the same shader in ring mode, so no sprite textures are uploaded and steady-state frames
//! allocate nothing.

use ezdit_core::{CursorShape, Point, Viewport};
use ezdit_model::CursorStyle;
use ezdit_scene::{RenderCursor, Scene};
use wgpu::util::DeviceExt;

/// Sprite base size in pixels at 1080p.
pub const CURSOR_BASE_PX: f64 = 27.0;

/// Resolved sprite metrics for one style/shape pair.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CursorMetrics {
    /// Sprite size in device pixels.
    pub size: f64,
    /// Hotspot x as a fraction of the sprite.
    pub hotspot_x: f64,
    /// Hotspot y as a fraction of the sprite.
    pub hotspot_y: f64,
    /// Style index: 0 precise, 1 soft, 2 outline, 3 native.
    pub style: f32,
    /// Shape index: 0 arrow/pointer, 1 text, 2 crosshair, 3 dot/ring.
    pub shape: f32,
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        min
    }
}

/// Resolves the pixel size and hotspot of a style/shape pair.
///
/// Hotspots are fractions of the sprite so the click point never drifts when the size changes.
/// The soft style always draws a dot.
#[must_use]
pub fn cursor_sprite_metrics(
    style: CursorStyle,
    shape: CursorShape,
    size_multiplier: f64,
    canvas_width: f64,
    canvas_height: f64,
) -> CursorMetrics {
    let short_side = if canvas_width.min(canvas_height) > 0.0 {
        canvas_width.min(canvas_height)
    } else {
        1080.0
    };
    let size = (CURSOR_BASE_PX * (short_side / 1080.0) * clamp(size_multiplier, 0.2, 4.0)).max(6.0);
    let theme = match style {
        CursorStyle::Precise => 0.0,
        CursorStyle::Soft => 1.0,
        CursorStyle::Outline => 2.0,
        // Native: white fill with a dark outline (shader style 3), drawn in
        // the recorded shape class like the other styles.
        CursorStyle::Native => 3.0,
    };
    let shape = if theme == 1.0 {
        3.0
    } else {
        match shape {
            CursorShape::Arrow | CursorShape::Pointer => 0.0,
            CursorShape::Text => 1.0,
            CursorShape::Crosshair => 2.0,
            _ => 3.0,
        }
    };
    let arrow = shape == 0.0;
    CursorMetrics {
        size,
        hotspot_x: if arrow { 0.1 } else { 0.5 },
        hotspot_y: if arrow { 0.06 } else { 0.5 },
        style: theme,
        shape,
    }
}

/// Maps a normalized cursor point to device pixels.
///
/// The scene-space mapping (through the clip layer's placed, camera-transformed rect and
/// its crop, or through the camera for canvas-normalized points) lives in
/// [`ezdit_scene::cursor_scene_point`] so preview, export and tests share one transform;
/// this wrapper only applies the viewport.
#[must_use]
pub fn write_cursor_point(
    scene: &Scene,
    viewport: Viewport,
    x: f64,
    y: f64,
    clip_id: Option<&ezdit_core::ClipId>,
) -> Point {
    let (px, py) = ezdit_scene::cursor_scene_point(scene, x, y, clip_id);
    Point::new(
        viewport.offset_x + px * viewport.scale,
        viewport.offset_y + py * viewport.scale,
    )
}

/// Everything the cursor shader needs for one draw, reusable across frames.
#[derive(Clone, Copy, Debug)]
pub struct CursorDrawInput {
    /// Hotspot in device pixels.
    pub center_x: f64,
    /// Hotspot in device pixels.
    pub center_y: f64,
    /// Sprite size in device pixels.
    pub size: f64,
    /// Hotspot fraction.
    pub hotspot_x: f64,
    /// Hotspot fraction.
    pub hotspot_y: f64,
    /// Opacity 0..1.
    pub opacity: f64,
    /// Style index.
    pub style: f32,
    /// Shape index.
    pub shape: f32,
    /// Blur offset across the full shutter, in device pixels.
    pub blur_x: f64,
    /// Blur offset across the full shutter, in device pixels.
    pub blur_y: f64,
    /// Any click ripple to draw.
    pub ripple_active: bool,
    /// Ripple centre in device pixels.
    pub ripple_x: f64,
    /// Ripple centre in device pixels.
    pub ripple_y: f64,
    /// Ripple progress 0..1.
    pub ripple_progress: f64,
    /// Ripple opacity 0..1.
    pub ripple_opacity: f64,
    /// Output width in device pixels.
    pub width: f32,
    /// Output height in device pixels.
    pub height: f32,
}

impl Default for CursorDrawInput {
    fn default() -> Self {
        Self {
            center_x: 0.0,
            center_y: 0.0,
            size: CURSOR_BASE_PX,
            hotspot_x: 0.5,
            hotspot_y: 0.5,
            opacity: 1.0,
            style: 0.0,
            shape: 0.0,
            blur_x: 0.0,
            blur_y: 0.0,
            ripple_active: false,
            ripple_x: 0.0,
            ripple_y: 0.0,
            ripple_progress: 0.0,
            ripple_opacity: 0.0,
            width: 1.0,
            height: 1.0,
        }
    }
}

impl CursorDrawInput {
    /// Fills the input for one frame without allocating.
    pub fn write(
        &mut self,
        scene: &Scene,
        viewport: Viewport,
        cursor: &RenderCursor,
        width: u32,
        height: u32,
    ) {
        let layer = cursor
            .clip_id
            .as_ref()
            .and_then(|id| scene.active_layers().iter().find(|layer| &layer.id == id));
        let style = layer.map_or(cursor.style, |layer| layer.cursor_style);
        let style = if cursor.style == CursorStyle::Precise {
            style
        } else {
            cursor.style
        };
        let multiplier = if cursor.size > 0.0 {
            cursor.size
        } else {
            // Matches `cursor_appearance`'s default arrow multiplier in ezdit-autoedit.
            layer.map_or(2.5, |layer| layer.cursor_size * 2.5)
        };
        let metrics = cursor_sprite_metrics(
            style,
            cursor.shape,
            multiplier,
            f64::from(width),
            f64::from(height),
        );
        let hotspot =
            write_cursor_point(scene, viewport, cursor.x, cursor.y, cursor.clip_id.as_ref());

        let short_side = f64::from(width.min(height));
        let blur_strength = if cursor.blur_active {
            clamp(cursor.blur_strength, 0.0, 1.0)
        } else {
            0.0
        };
        // Cap at 1.5% of the short side (16 px at 1080p, a 32 px tip-to-tail streak):
        // the previous 3% cap let velocity-gated blur ghost up to 64 px behind the
        // cursor on fast direction changes, reading as distortion around clicks.
        let blur_pixels = clamp(
            cursor.blur_length * short_side * blur_strength,
            0.0,
            short_side * 0.015,
        );
        let angle = if cursor.blur_angle.is_finite() {
            cursor.blur_angle
        } else {
            0.0
        };

        self.width = width as f32;
        self.height = height as f32;
        self.center_x = hotspot.x;
        self.center_y = hotspot.y;
        self.size = metrics.size;
        self.hotspot_x = metrics.hotspot_x;
        self.hotspot_y = metrics.hotspot_y;
        self.opacity = clamp(cursor.opacity, 0.0, 1.0);
        self.style = metrics.style;
        self.shape = metrics.shape;
        self.blur_x = angle.cos() * blur_pixels;
        self.blur_y = angle.sin() * blur_pixels;
        self.ripple_active =
            cursor.ripple_active && cursor.ripple_opacity > 0.001 && cursor.ripple_progress < 1.0;
        self.ripple_opacity = clamp(cursor.ripple_opacity, 0.0, 1.0);
        self.ripple_progress = clamp(cursor.ripple_progress, 0.0, 1.0);
        if self.ripple_active {
            let click = write_cursor_point(
                scene,
                viewport,
                cursor.ripple_x,
                cursor.ripple_y,
                cursor.clip_id.as_ref(),
            );
            self.ripple_x = click.x;
            self.ripple_y = click.y;
        } else {
            self.ripple_x = hotspot.x;
            self.ripple_y = hotspot.y;
        }
    }

    /// Whether the cursor should be drawn at all.
    #[must_use]
    pub fn visible(&self, scene: &Scene, cursor: &RenderCursor) -> bool {
        cursor.visible && (scene.cursor_enabled || cursor.force) && self.opacity > 0.001
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CursorUniform {
    center: [f32; 4],
    hotspot: [f32; 4],
    params: [f32; 4],
    modes: [f32; 4],
}

impl Default for CursorUniform {
    fn default() -> Self {
        Self {
            center: [0.0; 4],
            hotspot: [0.0; 4],
            params: [0.0; 4],
            modes: [0.0; 4],
        }
    }
}

fn ring_uniform(input: &CursorDrawInput) -> CursorUniform {
    let size = input.size * 2.2;
    CursorUniform {
        center: [
            input.ripple_x as f32,
            input.ripple_y as f32,
            size as f32,
            size as f32,
        ],
        hotspot: [0.5, 0.5, 0.0, 0.0],
        params: [
            input.width,
            input.height,
            input.ripple_opacity as f32,
            input.ripple_progress as f32,
        ],
        modes: [input.style, input.shape, 1.0, 0.0],
    }
}

fn cursor_uniform(input: &CursorDrawInput) -> CursorUniform {
    CursorUniform {
        center: [
            input.center_x as f32,
            input.center_y as f32,
            input.size as f32,
            input.size as f32,
        ],
        hotspot: [
            input.hotspot_x as f32,
            input.hotspot_y as f32,
            input.blur_x as f32,
            input.blur_y as f32,
        ],
        params: [input.width, input.height, input.opacity as f32, 0.0],
        modes: [input.style, input.shape, 0.0, 0.0],
    }
}

/// The cursor pipeline plus its two uniform slots (cursor and ripple).
pub(crate) struct CursorPass {
    pipeline: wgpu::RenderPipeline,
    uniforms: [wgpu::Buffer; 2],
    groups: [wgpu::BindGroup; 2],
}

impl CursorPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ezdit-cursor"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/cursor.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ezdit-cursor-layout"),
            entries: &[crate::background::uniform_entry(0)],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ezdit-cursor-pipeline-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ezdit-cursor-pipeline"),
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
        let make_buffer = |label: &str| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytemuck::bytes_of(&CursorUniform::default()),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            })
        };
        let uniforms = [
            make_buffer("ezdit-cursor-uniform"),
            make_buffer("ezdit-cursor-ring"),
        ];
        let make_group = |buffer: &wgpu::Buffer| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ezdit-cursor-bind-group"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            })
        };
        let groups = [make_group(&uniforms[0]), make_group(&uniforms[1])];
        Self {
            pipeline,
            uniforms,
            groups,
        }
    }

    /// Draws the ring (when active) and then the cursor into the target.
    pub(crate) fn draw(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        input: &CursorDrawInput,
        target: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        if input.ripple_active && input.ripple_opacity > 0.001 {
            queue.write_buffer(
                &self.uniforms[0],
                0,
                bytemuck::bytes_of(&ring_uniform(input)),
            );
        }
        queue.write_buffer(
            &self.uniforms[1],
            0,
            bytemuck::bytes_of(&cursor_uniform(input)),
        );
        let cursor_index = 1usize;
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ezdit-cursor-pass"),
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
        if input.ripple_active && input.ripple_opacity > 0.001 {
            pass.set_bind_group(0, &self.groups[0], &[]);
            pass.draw(0..4, 0..1);
        }
        pass.set_bind_group(0, &self.groups[cursor_index], &[]);
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precise_arrow_uses_the_tip_hotspot() {
        let metrics = cursor_sprite_metrics(
            CursorStyle::Precise,
            CursorShape::Arrow,
            1.0,
            1920.0,
            1080.0,
        );
        assert!((metrics.size - 27.0).abs() < 1e-6);
        assert!((metrics.hotspot_x - 0.1).abs() < 1e-6);
        assert!((metrics.hotspot_y - 0.06).abs() < 1e-6);
    }

    #[test]
    fn soft_style_always_draws_a_dot() {
        let metrics = cursor_sprite_metrics(
            CursorStyle::Soft,
            CursorShape::Crosshair,
            1.0,
            1920.0,
            1080.0,
        );
        assert_eq!(metrics.style, 1.0);
        assert_eq!(metrics.shape, 3.0);
        assert!((metrics.hotspot_x - 0.5).abs() < 1e-6);
    }

    #[test]
    fn size_scales_with_the_short_side_and_clamps() {
        let half =
            cursor_sprite_metrics(CursorStyle::Precise, CursorShape::Arrow, 1.0, 960.0, 540.0);
        assert!((half.size - 13.5).abs() < 1e-6);
        let huge = cursor_sprite_metrics(
            CursorStyle::Precise,
            CursorShape::Arrow,
            40.0,
            1920.0,
            1080.0,
        );
        assert!((huge.size - 108.0).abs() < 1e-6);
    }

    #[test]
    fn cursor_motion_blur_is_capped() {
        let scene = Scene {
            width: 1920,
            height: 1080,
            time: 0.0,
            background: ezdit_scene::SceneBackground::default(),
            layers: Vec::new(),
            layer_count: 0,
            blackout: 0.0,
            motion_blur: 0.0,
            cursor_enabled: true,
            camera: ezdit_scene::Camera::centered(1920.0, 1080.0),
            spotlight: ezdit_scene::SceneSpotlight::default(),
            lens: ezdit_scene::SceneLens::default(),
        };
        let cursor = RenderCursor {
            x: 0.5,
            y: 0.5,
            visible: true,
            opacity: 1.0,
            blur_active: true,
            blur_angle: 0.7,
            blur_strength: 1.0,
            blur_length: 10.0,
            ..RenderCursor::default()
        };
        let mut input = CursorDrawInput::default();
        input.write(
            &scene,
            Viewport {
                offset_x: 0.0,
                offset_y: 0.0,
                scale: 1.0,
            },
            &cursor,
            1920,
            1080,
        );
        let magnitude = input.blur_x.hypot(input.blur_y);
        assert!(
            magnitude <= 1080.0 * 0.015 + 1e-6,
            "blur streak {magnitude} px exceeds the 1.5% cap"
        );
        assert!(magnitude > 0.0, "blur should still be visible");
    }

    #[test]
    fn cursor_point_follows_the_camera() {
        let mut scene = Scene {
            width: 100,
            height: 100,
            time: 0.0,
            background: ezdit_scene::SceneBackground::default(),
            layers: Vec::new(),
            layer_count: 0,
            blackout: 0.0,
            motion_blur: 0.0,
            cursor_enabled: true,
            camera: ezdit_scene::Camera::centered(100.0, 100.0),
            spotlight: ezdit_scene::SceneSpotlight::default(),
            lens: ezdit_scene::SceneLens::default(),
        };
        scene.camera.scale = 2.0;
        scene.camera.center_x = 50.0;
        scene.camera.center_y = 50.0;
        let point = write_cursor_point(
            &scene,
            Viewport {
                offset_x: 0.0,
                offset_y: 0.0,
                scale: 1.0,
            },
            0.5,
            0.5,
            None,
        );
        assert!((point.x - 50.0).abs() < 1e-6);
        assert!((point.y - 50.0).abs() < 1e-6);
    }
}
