#![forbid(unsafe_code)]

//! Pure scene description shared by the preview and the exporter.
//!
//! The compositor never reads the project or the wall clock: [`SceneBuilder`] resolves clips,
//! transforms, camera, mask morphs, fades and prepared backgrounds for one timeline time, and the
//! same [`Scene`] feeds preview and export. This guarantees the WYSIWYG invariant.
//!
//! The renderer consumes this crate; this crate never depends on `wgpu` or any platform API.

use ezdit_core::{AssetId, ClipId, CursorShape};
use ezdit_model::{BackgroundType, CursorStyle, Project};
use serde::{Deserialize, Serialize};

pub mod blur;
pub mod captions;
pub mod keystrokes;
pub mod layout;
pub mod math;

pub use blur::{
    BlurBlockInit, BlurBounds, BlurContext, BlurSample, DEFAULT_BLUR_FADE, DEFAULT_BLUR_FEATHER,
    DEFAULT_BLUR_RADIUS, MAX_BLUR_BLOCKS, MAX_BLUR_SIZE, MIN_BLUR_SIZE, create_blur_block,
    normalize_blur_block, resolve_blur_follow, sample_blur_at, smooth_follow_point,
    write_blur_bounds, write_blur_sample,
};
pub use captions::{
    CAPTION_FONT_MONO, CAPTION_FONT_SANS, CAPTION_FONT_SERIF, CAPTION_REFERENCE_WIDTH,
    CaptionBlock, CaptionLayoutOptions, CaptionLine, CaptionMeasure, CaptionToken,
    ResolvedCaptionStyle, active_word_index, caption_at, caption_block_font, caption_fade_alpha,
    caption_font, captions_at, captions_opacity_at, highlighted_word_index, layout_caption_blocks,
    layout_caption_lines, resolve_caption_style,
};
pub use keystrokes::{
    DEFAULT_KEYSTROKE_OPACITY, DEFAULT_KEYSTROKE_THEME, KEYSTROKE_FONT_STACK,
    KEYSTROKE_REFERENCE_WIDTH, KeyLabelOs, KeystrokeChipLayout, KeystrokeLayoutOptions,
    KeystrokeMeasure, KeystrokeTheme, ResolvedKeystrokeStyle, active_keystrokes,
    display_keystroke_text, format_keystroke_text, keystroke_font, keystrokes_opacity_at,
    layout_keystroke_chips, resolve_keystroke_style,
};
pub use layout::{
    CameraResolution, CrossfadeWindow, MaskResolution, UvRect, ZoomSpotlightSample,
    background_preset_index, clip_alpha_at, clip_blackout_at, crossfade_duration, crossfade_window,
    device_frame_index, fit_cover_uv, frame_pad_for, mask_kind_index, padding_scale,
    project_tilt_point, select_camera_clip, write_cover_uv, write_mask_resolution,
    write_scene_layer_placement, write_spotlight,
};

/// Screen-space camera driven by timeline keyframes or auto-edit zoom blocks.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    pub scale: f64,
    pub center_x: f64,
    pub center_y: f64,
    pub velocity_x: f64,
    pub velocity_y: f64,
    pub velocity_scale: f64,
    /// Perspective pitch in radians (rotation about the horizontal axis); `0` = flat.
    /// Omitted from JSON while flat, keeping pre-tilt payloads byte-identical.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_x: f64,
    /// Perspective yaw in radians (rotation about the vertical axis); `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_y: f64,
    /// Perspective distance as a multiple of the layer's long side; `0` = no division.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub perspective: f64,
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

impl Default for Camera {
    fn default() -> Self {
        Self::identity()
    }
}

impl Camera {
    /// Returns the neutral 1× camera centred on a point.
    #[must_use]
    pub fn identity() -> Self {
        Self {
            scale: 1.0,
            center_x: 0.0,
            center_y: 0.0,
            velocity_x: 0.0,
            velocity_y: 0.0,
            velocity_scale: 0.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            perspective: 0.0,
        }
    }

    /// Returns the neutral 1× camera centred on the canvas.
    #[must_use]
    pub fn centered(width: f64, height: f64) -> Self {
        Self {
            center_x: width * 0.5,
            center_y: height * 0.5,
            ..Self::identity()
        }
    }
}

/// Project-space placement of one visible clip after transform and camera.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipPlacement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub radius: f64,
    pub opacity: f64,
}

/// One visible layer in the scene.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneLayer {
    pub id: ClipId,
    pub asset_id: AssetId,
    pub source_time: f64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation: f64,
    pub radius: f64,
    pub opacity: f64,
    pub crop_x: f64,
    pub crop_y: f64,
    pub crop_width: f64,
    pub crop_height: f64,
    pub shadow_opacity: f64,
    pub shadow_blur: f64,
    pub shadow_offset_y: f64,
    pub mask_kind: u8,
    pub mask_next_kind: u8,
    pub mask_morph: f64,
    pub mask_radius: f64,
    pub mask_feather: f64,
    pub border_width: f64,
    pub border_color: String,
    pub frame: u8,
    pub frame_pad: f64,
    pub frame_color: String,
    pub matte: bool,
    pub matte_softness: f64,
    /// Blur only the background behind the speaker (the matte stays sharp).
    pub background_blur: bool,
    /// Background blur strength in `0..=1`.
    pub background_blur_strength: f64,
    pub cursor_style: CursorStyle,
    pub cursor_size: f64,
    /// Perspective pitch in radians about the layer centre; `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_x: f64,
    /// Perspective yaw in radians about the layer centre; `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_y: f64,
    /// Perspective distance in layer pixels for the homography division; `0` = none.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub perspective: f64,
}

impl Default for SceneLayer {
    fn default() -> Self {
        Self {
            id: ClipId::from(""),
            asset_id: AssetId::from(""),
            source_time: 0.0,
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
            rotation: 0.0,
            radius: 0.0,
            opacity: 1.0,
            crop_x: 0.0,
            crop_y: 0.0,
            crop_width: 1.0,
            crop_height: 1.0,
            shadow_opacity: 0.0,
            shadow_blur: 0.0,
            shadow_offset_y: 0.0,
            mask_kind: 0,
            mask_next_kind: 0,
            mask_morph: 0.0,
            mask_radius: 0.0,
            mask_feather: 1.5,
            border_width: 0.0,
            border_color: String::from("#ffffff"),
            frame: 0,
            frame_pad: 0.0,
            frame_color: String::from("#0b0f14"),
            matte: false,
            matte_softness: 0.35,
            background_blur: false,
            background_blur_strength: 0.5,
            cursor_style: CursorStyle::Precise,
            cursor_size: 1.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            perspective: 0.0,
        }
    }
}

/// Background resolved for one frame.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneBackground {
    #[serde(rename = "type")]
    pub kind: BackgroundType,
    pub from: String,
    pub to: String,
    pub angle: f64,
    pub preset: i32,
    pub radial: bool,
    pub asset_id: Option<AssetId>,
    pub source_time: f64,
    pub blur: f64,
}

impl Default for SceneBackground {
    fn default() -> Self {
        Self {
            kind: BackgroundType::Color,
            from: String::from("#000000"),
            to: String::from("#000000"),
            angle: 0.0,
            preset: -1,
            radial: false,
            asset_id: None,
            source_time: 0.0,
            blur: 0.0,
        }
    }
}

/// Dimmed surround while a zoom is active.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneSpotlight {
    pub enabled: bool,
    pub center_x: f64,
    pub center_y: f64,
    pub radius: f64,
    pub feather: f64,
    pub dim: f64,
}

/// Everything the compositor needs for one frame.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub time: f64,
    pub background: SceneBackground,
    /// Layer pool; only the first [`Scene::layer_count`] entries are live.
    pub layers: Vec<SceneLayer>,
    pub layer_count: usize,
    pub blackout: f64,
    pub motion_blur: f64,
    pub cursor_enabled: bool,
    pub camera: Camera,
    pub spotlight: SceneSpotlight,
}

impl Scene {
    /// Returns the live layers, ignoring pooled slots left over from an earlier frame.
    #[must_use]
    pub fn active_layers(&self) -> &[SceneLayer] {
        &self.layers[..self.layer_count.min(self.layers.len())]
    }
}

/// One frame of synthetic cursor data.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderCursor {
    pub x: f64,
    pub y: f64,
    pub clip_id: Option<ClipId>,
    pub force: bool,
    pub visible: bool,
    pub opacity: f64,
    pub style: CursorStyle,
    pub shape: CursorShape,
    pub size: f64,
    pub blur_active: bool,
    pub blur_angle: f64,
    pub blur_strength: f64,
    pub blur_length: f64,
    pub ripple_active: bool,
    pub ripple_x: f64,
    pub ripple_y: f64,
    pub ripple_progress: f64,
    pub ripple_opacity: f64,
}

impl Default for RenderCursor {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            clip_id: None,
            force: false,
            visible: true,
            opacity: 1.0,
            style: CursorStyle::Precise,
            shape: CursorShape::Arrow,
            size: 1.0,
            blur_active: false,
            blur_angle: 0.0,
            blur_strength: 0.0,
            blur_length: 0.0,
            ripple_active: false,
            ripple_x: 0.0,
            ripple_y: 0.0,
            ripple_progress: 0.0,
            ripple_opacity: 0.0,
        }
    }
}

/// A low-resolution person alpha mask produced by the matte pipeline.
#[derive(Clone, Debug, PartialEq)]
pub struct MatteFrame {
    /// Mask width in pixels.
    pub width: u32,
    /// Mask height in pixels.
    pub height: u32,
    /// Row-major alpha values in `0..255`.
    pub alpha: Vec<u8>,
}

/// Synchronous mask lookup used by the compositor.
///
/// `source_time` is already in source-media seconds. Return `None` while the mask is not ready;
/// the layer renders unmasked instead of stalling.
pub trait MatteSource: Send + Sync {
    /// Returns the prepared mask for a clip at a source time.
    fn matte(&self, clip_id: &ClipId, source_time: f64) -> Option<&MatteFrame>;
}

/// Options for one scene build.
#[derive(Clone, Debug)]
pub struct BuildSceneOptions {
    /// Explicit camera; overrides keyframe cameras when present.
    pub camera: Option<Camera>,
    /// Set to `false` to ignore clip keyframe cameras.
    pub use_keyframe_camera: bool,
    /// Spotlight resolved from the active zoom segment by `ezdit-autoedit`.
    pub spotlight: Option<ZoomSpotlightSample>,
}

impl Default for BuildSceneOptions {
    fn default() -> Self {
        Self {
            camera: None,
            use_keyframe_camera: true,
            spotlight: None,
        }
    }
}

/// Reusable, allocation-stable scene builder.
///
/// Keep one builder per preview and one per export run. [`SceneBuilder::build`] reuses the layer
/// pool, so steady-state frames do not allocate.
pub struct SceneBuilder {
    scene: Scene,
    mask_scratch: MaskResolution,
}

impl SceneBuilder {
    /// Creates a builder sized for a project canvas.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            scene: Scene {
                width,
                height,
                time: 0.0,
                background: SceneBackground::default(),
                layers: Vec::with_capacity(8),
                layer_count: 0,
                blackout: 0.0,
                motion_blur: 0.0,
                cursor_enabled: false,
                camera: Camera::identity(),
                spotlight: SceneSpotlight::default(),
            },
            mask_scratch: MaskResolution::default(),
        }
    }

    /// Resizes the canvas and clears the layer pool.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.scene.width = width;
        self.scene.height = height;
        self.scene.layers.clear();
        self.scene.layer_count = 0;
    }

    /// Builds the scene for one timeline time.
    ///
    /// The returned scene borrows the builder and is overwritten by the next call.
    pub fn build(&mut self, project: &Project, time: f64, options: &BuildSceneOptions) -> &Scene {
        let canvas_width = f64::from(project.canvas.width.max(1));
        let canvas_height = f64::from(project.canvas.height.max(1));

        let scene = &mut self.scene;
        scene.width = canvas_width as u32;
        scene.height = canvas_height as u32;
        scene.time = time;
        scene.layer_count = 0;
        scene.blackout = 0.0;
        scene.motion_blur = 0.0;
        scene.cursor_enabled = false;

        layout::write_background(scene, project, time);

        let source = if options.camera.is_none() && options.use_keyframe_camera {
            layout::select_camera_clip(project, time)
        } else {
            None
        };
        let resolution = layout::resolve_camera(
            &mut scene.camera,
            project,
            time,
            options,
            source,
            canvas_width,
            canvas_height,
        );
        layout::write_spotlight(
            &mut scene.spotlight,
            options.spotlight.as_ref(),
            &scene.camera,
            canvas_width,
            canvas_height,
            resolution.focus_x,
            resolution.focus_y,
        );

        let padding = project.background.padding;
        let mut count = 0usize;
        // Track order is top-most first; draw bottom-most first for correct alpha.
        for track in project.tracks.iter().rev() {
            if track.kind != ezdit_model::TrackKind::Video || track.muted {
                continue;
            }
            for clip in &track.clips {
                if clip.kind == ezdit_model::ClipKind::Audio {
                    continue;
                }
                let alpha = layout::clip_alpha_at(track, clip, time);
                if alpha <= 0.0 {
                    continue;
                }
                let use_keyframes = source.is_none_or(|source| source.id != clip.id);
                let layer = layer_slot(&mut scene.layers, count);
                layout::write_layer(
                    layer,
                    clip,
                    time,
                    use_keyframes,
                    padding,
                    &scene.camera,
                    canvas_width,
                    canvas_height,
                    &mut self.mask_scratch,
                    // The webcam bubble is pinned to canvas coordinates: screen zoom and pan
                    // never move, scale or crop it.
                    clip.kind != ezdit_model::ClipKind::Webcam,
                );
                layer.opacity = math::clamp(layer.opacity * alpha, 0.0, 1.0);
                if layer.opacity <= 0.0 {
                    continue;
                }
                if clip.effects.cursor_visible() {
                    scene.cursor_enabled = true;
                }
                scene.blackout = scene
                    .blackout
                    .max(layout::clip_blackout_at(track, clip, time));
                scene.motion_blur =
                    scene
                        .motion_blur
                        .max(math::clamp(clip.effects.motion_blur, 0.0, 1.0));
                count += 1;
            }
        }

        scene.layer_count = count;
        scene
    }

    /// Borrows the last built scene.
    #[must_use]
    pub fn scene(&self) -> &Scene {
        &self.scene
    }
}

fn layer_slot(layers: &mut Vec<SceneLayer>, index: usize) -> &mut SceneLayer {
    if index >= layers.len() {
        layers.push(SceneLayer::default());
    }
    &mut layers[index]
}

/// Copy `source` into `target` reusing the existing allocation when possible.
pub(crate) fn assign_string(target: &mut String, source: &str) {
    if target != source {
        target.clear();
        target.push_str(source);
    }
}

/// Builds a scene without keeping the builder around. Used by export and thumbnails.
#[must_use]
pub fn build_scene(project: &Project, time: f64, options: &BuildSceneOptions) -> Scene {
    let mut builder = SceneBuilder::new(project.canvas.width, project.canvas.height);
    builder.build(project, time, options).clone()
}

/// Finds the scene layer for a clip id.
#[must_use]
pub fn find_scene_layer<'a>(scene: &'a Scene, clip_id: &ClipId) -> Option<&'a SceneLayer> {
    scene
        .active_layers()
        .iter()
        .find(|layer| &layer.id == clip_id)
}

/// Maps a normalized cursor point into scene (project) pixels for this frame.
///
/// `x`/`y` are normalized to the cursor's source clip (`0..=1` across the recorded screen).
/// With a `clip_id` the point is mapped through that layer's placed rectangle — which
/// already carries the clip transform, composition padding and the zoom/pan camera — and
/// inverted through its crop, so the cursor tip stays glued to the exact screen pixel it
/// was recorded over at any zoom. Layer rotation is applied about the layer centre, exactly
/// as the layer shader rotates the textured quad.
///
/// Without a matching layer the point is treated as normalized canvas coordinates and
/// mapped through the camera directly (the synthetic-cursor contract).
#[must_use]
pub fn cursor_scene_point(scene: &Scene, x: f64, y: f64, clip_id: Option<&ClipId>) -> (f64, f64) {
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    if let Some(layer) = clip_id.and_then(|id| find_scene_layer(scene, id)) {
        // Invert the crop: the source point's fraction across the *placed* layer. (The
        // forward `crop_x + x * crop_width` form treated `x` as already crop-local and
        // drifted as soon as a clip was cropped.)
        let u = if layer.crop_width > math::EPSILON {
            (x - layer.crop_x) / layer.crop_width
        } else {
            x
        };
        let v = if layer.crop_height > math::EPSILON {
            (y - layer.crop_y) / layer.crop_height
        } else {
            y
        };
        let dx = (u - 0.5) * layer.width;
        let dy = (v - 0.5) * layer.height;
        let (sin, cos) = layer.rotation.sin_cos();
        let rotated_x = dx * cos - dy * sin;
        let rotated_y = dx * sin + dy * cos;
        // Same rotation-then-tilt order as the clip shader, so the tip stays on its pixel
        // even while the plane is perspective-tilted by a 3D zoom effect.
        return layout::project_tilt_point(
            layer.x + layer.width * 0.5,
            layer.y + layer.height * 0.5,
            rotated_x,
            rotated_y,
            layer.tilt_x,
            layer.tilt_y,
            layer.perspective,
        );
    }
    let camera = scene.camera;
    let flat_x = f64::from(scene.width) * 0.5
        + (x * f64::from(scene.width) - camera.center_x) * camera.scale;
    let flat_y = f64::from(scene.height) * 0.5
        + (y * f64::from(scene.height) - camera.center_y) * camera.scale;
    let long_side = f64::from(scene.width).max(f64::from(scene.height));
    layout::project_tilt_point(
        f64::from(scene.width) * 0.5,
        f64::from(scene.height) * 0.5,
        flat_x - f64::from(scene.width) * 0.5,
        flat_y - f64::from(scene.height) * 0.5,
        camera.tilt_x,
        camera.tilt_y,
        if camera.perspective > 0.0 {
            camera.perspective * long_side
        } else {
            0.0
        },
    )
}

/// Writes the placed rectangle of a rendered layer into `out`, for selection handles and
/// snapping.
///
/// Reads the layer from an already built [`Scene`], so handles always sit exactly on the rendered
/// pixels: camera, clip keyframes and crossfade opacity are resolved once by [`SceneBuilder`].
/// Returns `false` while the clip is not visible in that frame.
pub fn write_clip_placement(scene: &Scene, clip_id: &ClipId, out: &mut ClipPlacement) -> bool {
    let Some(layer) = find_scene_layer(scene, clip_id) else {
        return false;
    };
    layout::write_scene_layer_placement(out, layer);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_clamps_into_the_unit_square() {
        assert_eq!(math::clamp_crop(0.5, 0.5, 0.9, 0.9), (0.5, 0.5, 0.5, 0.5));
        assert_eq!(math::clamp_crop(-1.0, 2.0, 4.0, 4.0), (0.0, 1.0, 1.0, 0.0));
    }

    #[test]
    fn visibility_is_half_open() {
        assert!(math::clip_is_visible(1.0, 2.0, 1.0));
        assert!(math::clip_is_visible(1.0, 2.0, 2.999));
        assert!(!math::clip_is_visible(1.0, 2.0, 3.0));
        assert!(!math::clip_is_visible(1.0, 0.0, 1.0));
    }

    #[test]
    fn assign_string_reuses_capacity() {
        let mut target = String::with_capacity(32);
        assign_string(&mut target, "first");
        let capacity = target.capacity();
        assign_string(&mut target, "second");
        assert_eq!(target, "second");
        assert_eq!(target.capacity(), capacity);
    }

    fn screen_project(transform: ezdit_model::Transform) -> Project {
        use ezdit_model::{
            Canvas, Clip, ClipEffects, ClipKeyframes, ClipKind, ProjectId, Track, TrackKind,
        };
        Project {
            version: ezdit_model::PROJECT_VERSION,
            id: ProjectId::from("cursor-zoom"),
            name: "Cursor zoom".into(),
            created_at: String::new(),
            updated_at: String::new(),
            canvas: Canvas {
                width: 1920,
                height: 1080,
                fps: 60.0,
            },
            background: ezdit_model::Background::default(),
            tracks: vec![Track {
                id: "video".into(),
                kind: TrackKind::Video,
                name: "Video".into(),
                muted: false,
                locked: false,
                clips: vec![Clip {
                    id: ClipId::from("clip-screen"),
                    name: "screen".into(),
                    kind: ClipKind::Screen,
                    start: 0.0,
                    duration: 10.0,
                    source_in: 0.0,
                    media_id: None,
                    transform,
                    keyframes: ClipKeyframes::default(),
                    volume: 1.0,
                    fade_in: 0.0,
                    fade_out: 0.0,
                    video_fade_in: 0.0,
                    video_fade_out: 0.0,
                    crossfade: None,
                    muted: false,
                    effects: ClipEffects {
                        cursor: true,
                        ..ClipEffects::default()
                    },
                    shadow: None,
                    crop: None,
                    mask: None,
                    frame: None,
                    extra: serde_json::Map::new(),
                }],
                extra: serde_json::Map::new(),
            }],
            captions: Vec::new(),
            zooms: None,
            blurs: None,
            keystrokes: None,
            keystroke_style: None,
            assets: None,
            extra: serde_json::Map::new(),
        }
    }

    fn full_transform() -> ezdit_model::Transform {
        ezdit_model::Transform {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1080.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 0.0,
        }
    }

    fn zoom_camera(scale: f64, center_x: f64, center_y: f64) -> BuildSceneOptions {
        BuildSceneOptions {
            camera: Some(Camera {
                scale,
                center_x,
                center_y,
                ..Camera::identity()
            }),
            use_keyframe_camera: false,
            spotlight: None,
        }
    }

    #[test]
    fn cursor_tip_lands_at_viewport_centre_when_zoom_centres_on_the_click() {
        // The required case: a click at normalized screen point (0.25, 0.75) under a 2.0x
        // zoom centred on that same point must render the cursor tip at the exact centre
        // of the zoomed viewport — the zoomed pixel (0.25, 0.75) sits there.
        let project = screen_project(full_transform());
        let scene = build_scene(&project, 5.0, &zoom_camera(2.0, 480.0, 810.0));
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen")).expect("screen layer");
        assert!(
            (layer.width - 3840.0).abs() < 1e-9 && (layer.height - 2160.0).abs() < 1e-9,
            "zoomed layer {layer:?}"
        );
        let (px, py) = cursor_scene_point(&scene, 0.25, 0.75, Some(&ClipId::from("clip-screen")));
        assert!(
            (px - 960.0).abs() < 0.5 && (py - 540.0).abs() < 0.5,
            "cursor tip ({px}, {py}) must land at the viewport centre (960, 540)"
        );
    }

    #[test]
    fn cursor_follows_the_placed_layer_under_zoom_not_the_canvas() {
        // A recorded screen clip sits placed and scaled inside the canvas (the shape the
        // recorder import produces). The cursor must follow that layer's pixels, not the
        // full-canvas shortcut, which drifts further the harder the zoom pushes.
        let project = screen_project(ezdit_model::Transform {
            x: 138.3,
            y: 65.1,
            width: 1600.0,
            height: 900.0,
            scale: 1.1158,
            rotation: 0.0,
            opacity: 1.0,
            radius: 32.0,
        });
        let scene = build_scene(&project, 5.0, &zoom_camera(2.0, 480.0, 810.0));
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen")).expect("screen layer");
        let (px, py) = cursor_scene_point(&scene, 0.25, 0.75, Some(&ClipId::from("clip-screen")));
        let expected = (layer.x + 0.25 * layer.width, layer.y + 0.75 * layer.height);
        assert!(
            (px - expected.0).abs() < 0.5 && (py - expected.1).abs() < 0.5,
            "cursor ({px}, {py}) must sit on the zoomed layer pixel {expected:?}"
        );
        // And it is genuinely the layer mapping, not the canvas shortcut that happens to
        // agree for a full-bleed clip.
        let (canvas_px, canvas_py) = cursor_scene_point(&scene, 0.25, 0.75, None);
        assert!(
            (px - canvas_px).abs() > 1.0 || (py - canvas_py).abs() > 1.0,
            "placed-layer cursor must differ from the canvas fallback"
        );
    }

    #[test]
    fn cursor_scene_point_inverts_crop_and_applies_rotation() {
        let layer = SceneLayer {
            id: ClipId::from("clip-screen"),
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 400.0,
            crop_x: 0.25,
            crop_y: 0.0,
            crop_width: 0.5,
            crop_height: 1.0,
            rotation: std::f64::consts::FRAC_PI_2,
            ..SceneLayer::default()
        };
        let scene = Scene {
            width: 1920,
            height: 1080,
            time: 0.0,
            background: SceneBackground::default(),
            layers: vec![layer],
            layer_count: 1,
            blackout: 0.0,
            motion_blur: 0.0,
            cursor_enabled: true,
            camera: Camera::identity(),
            spotlight: SceneSpotlight::default(),
        };
        let id = ClipId::from("clip-screen");
        // Source point at the crop's left edge: fraction 0 across the placed layer, i.e.
        // local (-400, 0); rotated +90 degrees about the centre (500, 250) -> (500, -150).
        let (px, py) = cursor_scene_point(&scene, 0.25, 0.5, Some(&id));
        assert!(
            (px - 500.0).abs() < 0.5 && (py + 150.0).abs() < 0.5,
            "rotated crop-edge cursor ({px}, {py})"
        );
    }

    #[test]
    fn tilt_projection_is_identity_without_tilt_and_symmetric() {
        // No pitch/yaw: the point lands exactly where the flat quad put it.
        assert_eq!(
            layout::project_tilt_point(960.0, 540.0, 300.0, -120.0, 0.0, 0.0, 3000.0),
            (1260.0, 420.0)
        );
        // Mirrored yaw mirrors the projected point about the centre.
        let right = layout::project_tilt_point(960.0, 540.0, 400.0, 0.0, 0.0, 0.12, 2600.0);
        let left = layout::project_tilt_point(960.0, 540.0, -400.0, 0.0, 0.0, -0.12, 2600.0);
        assert!((right.0 - (1920.0 - left.0)).abs() < 1e-9);
        assert!((right.1 - left.1).abs() < 1e-9);
        // The centre itself never moves, whatever the tilt.
        assert_eq!(
            layout::project_tilt_point(960.0, 540.0, 0.0, 0.0, 0.2, -0.15, 1800.0),
            (960.0, 540.0)
        );
    }

    #[test]
    fn cursor_stays_on_its_pixel_under_3d_tilt() {
        let project = screen_project(full_transform());
        let options = BuildSceneOptions {
            camera: Some(Camera {
                scale: 2.0,
                center_x: 480.0,
                center_y: 810.0,
                tilt_x: 0.07,
                tilt_y: -0.11,
                perspective: 3.0,
                ..Camera::identity()
            }),
            use_keyframe_camera: false,
            spotlight: None,
        };
        let scene = build_scene(&project, 5.0, &options);
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen")).expect("screen layer");
        assert!(
            layer.tilt_x.abs() > 0.0 && layer.perspective > 0.0,
            "{layer:?}"
        );
        let (px, py) = cursor_scene_point(&scene, 0.25, 0.75, Some(&ClipId::from("clip-screen")));
        // Manual expectation: flat layer point, then the same tilt the shader applies.
        let flat = (layer.x + 0.25 * layer.width, layer.y + 0.75 * layer.height);
        let expected = layout::project_tilt_point(
            layer.x + layer.width * 0.5,
            layer.y + layer.height * 0.5,
            flat.0 - (layer.x + layer.width * 0.5),
            flat.1 - (layer.y + layer.height * 0.5),
            layer.tilt_x,
            layer.tilt_y,
            layer.perspective,
        );
        assert!(
            (px - expected.0).abs() < 0.5 && (py - expected.1).abs() < 0.5,
            "tilted cursor ({px}, {py}) must match the shader projection {expected:?}"
        );
        // And the tilt genuinely moved it off the flat position.
        assert!(
            (px - flat.0).abs() > 1.0 || (py - flat.1).abs() > 1.0,
            "tilt should displace the corner point from flat {flat:?}"
        );
    }

    #[test]
    fn webcam_layer_never_tilts() {
        use ezdit_model::ClipKind;
        let mut project = screen_project(full_transform());
        if let Some(clip) = project
            .tracks
            .first_mut()
            .and_then(|track| track.clips.first_mut())
        {
            clip.kind = ClipKind::Webcam;
        }
        let options = BuildSceneOptions {
            camera: Some(Camera {
                scale: 2.0,
                tilt_x: 0.1,
                tilt_y: 0.1,
                perspective: 3.0,
                ..Camera::identity()
            }),
            use_keyframe_camera: false,
            spotlight: None,
        };
        let scene = build_scene(&project, 5.0, &options);
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen")).expect("webcam layer");
        assert_eq!(
            (layer.tilt_x, layer.tilt_y, layer.perspective),
            (0.0, 0.0, 0.0)
        );
    }
}
