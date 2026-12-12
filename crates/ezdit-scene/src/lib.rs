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
    CAMERA_FOCUS_FALLBACK_RADIUS, CAMERA_FOCUS_SCREEN_SCALE, CameraFocusTarget, CameraResolution,
    CrossfadeWindow, MaskResolution, UvRect, ZoomSpotlightSample, apply_camera_focus,
    background_preset_index, camera_focus_weight, camera_focus_weight_at, clip_alpha_at,
    clip_blackout_at, crossfade_duration, crossfade_window, device_frame_index, fit_cover_uv,
    frame_pad_for, mask_kind_index, padding_scale, project_tilt_point,
    project_tilt_point_with_roll, select_camera_clip, write_cover_uv, write_lens,
    write_mask_resolution, write_scene_layer_placement, write_spotlight,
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
    /// Z-roll in radians, applied in-plane before pitch/yaw; `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_z: f64,
    /// Window shift toward the focus as a fraction of the canvas size.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_offset_x: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_offset_y: f64,
    /// Window depth lift in `0..=1`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_lift: f64,
    /// Drop-shadow shift opposite the tilt, as a fraction of the layer's short side.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_x: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_y: f64,
    /// Shadow depth boost in `0..=1`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_lift: f64,
    /// Background counter-parallax offset in UV units.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub bg_offset_x: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub bg_offset_y: f64,
    /// Background plane scale; `1` = identity.
    #[serde(default = "default_bg_scale", skip_serializing_if = "is_one_f64")]
    pub bg_scale: f64,
    /// Depth-of-field blur boost in `0..=1` for the background plane.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub bg_blur_boost: f64,
    /// Optical barrel distortion coefficient; `0` = straight (Lens effect only).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub lens_distortion: f64,
    /// Soft focus vignette strength in `0..=1` (Lens effect only).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub lens_vignette: f64,
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

fn is_one_f64(value: &f64) -> bool {
    *value == 1.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

const fn default_bg_scale() -> f64 {
    1.0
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
            tilt_z: 0.0,
            window_offset_x: 0.0,
            window_offset_y: 0.0,
            window_lift: 0.0,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            shadow_lift: 0.0,
            bg_offset_x: 0.0,
            bg_offset_y: 0.0,
            bg_scale: 1.0,
            bg_blur_boost: 0.0,
            lens_distortion: 0.0,
            lens_vignette: 0.0,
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
    /// `true` for webcam clips: pinned to canvas coordinates and exempt from
    /// the Lens post warp, which the compositor applies before drawing them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_webcam: bool,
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
    /// Z-roll in radians about the layer centre; `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_z: f64,
    /// Horizontal drop-shadow shift in layer (project) pixels, opposite the tilt.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_x: f64,
    /// Window depth-lift shadow boost in `0..=1` (tilt + explicit lift combined
    /// by the renderer into opacity/blur growth).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_lift: f64,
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
            is_webcam: false,
            cursor_style: CursorStyle::Precise,
            cursor_size: 1.0,
            tilt_x: 0.0,
            tilt_y: 0.0,
            perspective: 0.0,
            tilt_z: 0.0,
            shadow_offset_x: 0.0,
            shadow_lift: 0.0,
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
    /// Zoom counter-parallax offset in UV units; `0` = the background plane is static.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub parallax_x: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub parallax_y: f64,
    /// Background plane scale; `1` = identity. Magnifying the far plane is what
    /// sells the depth separation behind the lifted window.
    #[serde(default = "default_bg_scale", skip_serializing_if = "is_one_f64")]
    pub parallax_scale: f64,
    /// Depth-of-field blur boost in `0..=1` added on top of the authored `blur`
    /// (already folded into [`SceneBackground::blur`] for the blur chain).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub blur_boost: f64,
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
            parallax_x: 0.0,
            parallax_y: 0.0,
            parallax_scale: 1.0,
            blur_boost: 0.0,
        }
    }
}

/// Optical lens treatment for one frame (Lens zoom effect only).
///
/// `center_x`/`center_y` are canvas pixels near the zoom focus; the post pass
/// warps sampling radially around that centre and darkens the rim. Inactive
/// (both strengths `0`) lenses are omitted from JSON and cost nothing.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneLens {
    pub distortion: f64,
    pub vignette: f64,
    pub center_x: f64,
    pub center_y: f64,
}

impl SceneLens {
    /// `true` when the lens leaves the frame untouched.
    #[must_use]
    pub fn is_inactive(self) -> bool {
        self.distortion == 0.0 && self.vignette == 0.0
    }
}

fn is_inactive_lens(value: &SceneLens) -> bool {
    value.is_inactive()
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
    /// Optical lens warp for the post pass; omitted from JSON while inactive.
    #[serde(default, skip_serializing_if = "is_inactive_lens")]
    pub lens: SceneLens,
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
                lens: SceneLens::default(),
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
        scene.lens = SceneLens::default();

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
        // The background (parallax + depth-of-field boost) and the lens warp both
        // ride the resolved camera, so they resolve after it.
        layout::write_background(scene, project, time);
        layout::write_lens(
            &mut scene.lens,
            &scene.camera,
            canvas_width,
            canvas_height,
            resolution.focus_x,
            resolution.focus_y,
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

        // Camera fullscreen envelope: only bites while a webcam layer is
        // actually on screen, and is exactly `0` outside every segment, so
        // scenes without the effect build byte-identically to before.
        let has_webcam = project.tracks.iter().any(|track| {
            track.kind == ezdit_model::TrackKind::Video
                && !track.muted
                && track
                    .clips
                    .iter()
                    .filter(|clip| clip.kind == ezdit_model::ClipKind::Webcam)
                    .any(|clip| {
                        clip.transform.opacity > 0.0
                            && layout::clip_alpha_at(track, clip, time) > 0.0
                    })
        });
        let focus_weight = if has_webcam {
            layout::camera_focus_weight_at(&project.camera_focus, time)
        } else {
            0.0
        };
        // The camera morphs into the screen layer's exact rendered rect (and
        // radius and mask; its shadow is not copied — the webcam's fades to
        // 0), resolved before any layer is faded so the target is the space
        // the screen occupied at this instant.
        let focus_target = if focus_weight > 0.0 {
            Some(layout::resolve_camera_focus_target(
                project,
                time,
                source.map(|clip| &clip.id),
                &scene.camera,
            ))
        } else {
            None
        };

        let padding = project.background.padding;
        let mut count = 0usize;
        // Track order is top-most first; draw bottom-most first for correct alpha.
        // Webcam clips are emitted in a second pass after every screen/video
        // clip, so the camera ALWAYS renders on top of the screen/video
        // layers regardless of which track it sits on. Relative track order
        // is preserved within each pass.
        for webcam_pass in [false, true] {
            for track in project.tracks.iter().rev() {
                if track.kind != ezdit_model::TrackKind::Video || track.muted {
                    continue;
                }
                for clip in &track.clips {
                    if clip.kind == ezdit_model::ClipKind::Audio {
                        continue;
                    }
                    if (clip.kind == ezdit_model::ClipKind::Webcam) != webcam_pass {
                        continue;
                    }
                    let alpha = layout::clip_alpha_at(track, clip, time);
                    if alpha <= 0.0 {
                        continue;
                    }
                    let use_keyframes = source.is_none_or(|source| source.id != clip.id);
                    let layer = layer_slot(&mut scene.layers, count);
                    // At the exact end of the last clip on the track, sample just inside the
                    // clip so the held final frame resolves to a real source frame instead of
                    // a source time at/past the end of the media.
                    let layer_time =
                        layout::held_end_sample_time(track, clip, time).unwrap_or(time);
                    layout::write_layer(
                        layer,
                        clip,
                        layer_time,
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
                    if let Some(target) = &focus_target {
                        layout::apply_camera_focus(
                            layer,
                            clip.kind == ezdit_model::ClipKind::Webcam,
                            focus_weight,
                            canvas_width,
                            canvas_height,
                            target,
                        );
                    }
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
        // Clip rotation only here; the Z-roll is applied inside the tilt projection,
        // in the same order the shader adds it before the pitch/yaw homography.
        let (sin, cos) = layer.rotation.sin_cos();
        let rotated_x = dx * cos - dy * sin;
        let rotated_y = dx * sin + dy * cos;
        // Same rotation-then-tilt order as the clip shader, so the tip stays on its pixel
        // even while the plane is perspective-tilted by a 3D zoom effect.
        return layout::project_tilt_point_with_roll(
            layer.x + layer.width * 0.5,
            layer.y + layer.height * 0.5,
            rotated_x,
            rotated_y,
            layer.tilt_x,
            layer.tilt_y,
            layer.tilt_z,
            layer.perspective,
        );
    }
    let camera = scene.camera;
    let flat_x = f64::from(scene.width) * 0.5
        + (x * f64::from(scene.width) - camera.center_x) * camera.scale;
    let flat_y = f64::from(scene.height) * 0.5
        + (y * f64::from(scene.height) - camera.center_y) * camera.scale;
    let long_side = f64::from(scene.width).max(f64::from(scene.height));
    layout::project_tilt_point_with_roll(
        f64::from(scene.width) * 0.5,
        f64::from(scene.height) * 0.5,
        flat_x - f64::from(scene.width) * 0.5,
        flat_y - f64::from(scene.height) * 0.5,
        camera.tilt_x,
        camera.tilt_y,
        camera.tilt_z,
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
            camera_focus: Vec::new(),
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
    fn background_blur_propagates_from_project_to_scene() {
        let mut project = screen_project(full_transform());
        project.background.kind = ezdit_model::BackgroundType::Image;
        project.background.asset_id = Some(AssetId::from("background-image"));
        project.background.blur = 42.0;
        let scene = build_scene(&project, 0.0, &BuildSceneOptions::default());
        assert_eq!(scene.background.kind, ezdit_model::BackgroundType::Image);
        assert_eq!(scene.background.blur, 42.0);
        assert_eq!(
            scene.background.asset_id.as_ref().map(|id| id.as_str()),
            Some("background-image")
        );

        project.background.blur = 250.0;
        let scene = build_scene(&project, 0.0, &BuildSceneOptions::default());
        assert_eq!(scene.background.blur, 100.0);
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
            lens: SceneLens::default(),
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
    fn first_frame_is_visible_at_zero() {
        // Regression: a freshly imported clip at t=0 must resolve to a layer sampling the
        // first source frame, not blank canvas.
        let project = screen_project(full_transform());
        let scene = build_scene(&project, 0.0, &BuildSceneOptions::default());
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen"))
            .expect("the clip is visible at t=0");
        assert_eq!(layer.source_time, 0.0);
        let track = &project.tracks[0];
        assert_eq!(layout::clip_alpha_at(track, &track.clips[0], 0.0), 1.0);
    }

    #[test]
    fn last_frame_is_held_at_the_exact_end_of_the_last_clip() {
        // Regression: playback parks the playhead at exactly the project duration, which is
        // the last clip's end; the half-open range used to drop the clip there and flash
        // blank canvas instead of holding the final frame.
        let project = screen_project(full_transform());
        let track = &project.tracks[0];
        let clip = &track.clips[0];
        assert_eq!(layout::clip_alpha_at(track, clip, 10.0), 1.0);
        assert_eq!(
            layout::clip_alpha_at(track, clip, 11.0),
            0.0,
            "the hold is one instant at the end, not a freeze past it"
        );

        let scene = build_scene(&project, 10.0, &BuildSceneOptions::default());
        let layer = find_scene_layer(&scene, &ClipId::from("clip-screen"))
            .expect("the last clip holds its final frame at t=duration");
        assert!(
            layer.source_time < 10.0 && layer.source_time > 9.999,
            "the held frame samples just inside the clip, got {}",
            layer.source_time
        );
        assert!(
            (layer.source_time - 9.9999).abs() < 1e-9,
            "held source time is end - epsilon, got {}",
            layer.source_time
        );

        let past = build_scene(&project, 11.0, &BuildSceneOptions::default());
        assert!(
            find_scene_layer(&past, &ClipId::from("clip-screen")).is_none(),
            "past the parked end the clip is gone (a real gap)"
        );
    }

    #[test]
    fn interior_cut_does_not_hold_the_previous_clip() {
        // At a cut (t == previous.end == next.start) the successor owns the instant; only
        // the final clip of the timeline holds at its end.
        let mut project = screen_project(full_transform());
        project.tracks[0].clips[0].duration = 5.0;
        let mut second = project.tracks[0].clips[0].clone();
        second.id = ClipId::from("clip-second");
        second.start = 5.0;
        project.tracks[0].clips.push(second);

        let cut = build_scene(&project, 5.0, &BuildSceneOptions::default());
        let ids: Vec<&str> = cut
            .active_layers()
            .iter()
            .map(|layer| layer.id.as_str())
            .collect();
        assert_eq!(ids, ["clip-second"], "the successor owns the cut instant");

        let end = build_scene(&project, 10.0, &BuildSceneOptions::default());
        let layer = find_scene_layer(&end, &ClipId::from("clip-second"))
            .expect("the final clip holds at the timeline end");
        assert!(
            (layer.source_time - 4.9999).abs() < 1e-9,
            "held source time is source_in + duration - epsilon, got {}",
            layer.source_time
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
            (layer.tilt_x, layer.tilt_y, layer.tilt_z, layer.perspective),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_eq!(layer.shadow_lift, 0.0);
        assert_eq!(layer.shadow_offset_x, 0.0);
    }

    #[test]
    fn webcam_renders_on_top_even_when_its_track_is_below_the_screen_track() {
        use ezdit_model::{ClipKind, Track, TrackKind};
        // Track order is top-most first: the screen track sits ABove the webcam
        // track, so a plain bottom-to-top pass would draw the webcam first and
        // bury it under the screen. The two-pass build must still emit the
        // webcam layer AFTER (on top of) the screen layer.
        let mut project = screen_project(full_transform());
        let mut webcam = project.tracks[0].clips[0].clone();
        webcam.id = ClipId::from("clip-webcam");
        webcam.kind = ClipKind::Webcam;
        webcam.effects = ezdit_model::ClipEffects::default();
        project.tracks.push(Track {
            id: "track-webcam".into(),
            kind: TrackKind::Video,
            name: "Webcam".into(),
            muted: false,
            locked: false,
            clips: vec![webcam],
            extra: serde_json::Map::new(),
        });

        let scene = build_scene(&project, 5.0, &BuildSceneOptions::default());
        let ids: Vec<&str> = scene
            .active_layers()
            .iter()
            .map(|layer| layer.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["clip-screen", "clip-webcam"],
            "webcam layer is emitted after (on top of) the screen layer"
        );
        assert!(scene.active_layers()[1].is_webcam);
        assert!(!scene.active_layers()[0].is_webcam);
    }

    #[test]
    fn zoom_dynamics_propagate_distinctly_into_scene() {
        use ezdit_model::ZoomEffect;
        let project = screen_project(full_transform());
        let camera_for = |effect: ZoomEffect| {
            let tilt = effect.tilt(1.0, 1.0, 0.5, 0.0);
            Camera {
                scale: 2.0,
                center_x: 960.0,
                center_y: 540.0,
                tilt_x: tilt.pitch,
                tilt_y: tilt.yaw,
                tilt_z: tilt.roll,
                perspective: tilt.perspective,
                window_offset_x: tilt.window_offset_x,
                window_offset_y: tilt.window_offset_y,
                window_lift: tilt.window_lift,
                shadow_offset_x: tilt.shadow_offset_x,
                shadow_offset_y: tilt.shadow_offset_y,
                shadow_lift: tilt.shadow_lift,
                bg_offset_x: tilt.bg_offset_x,
                bg_offset_y: tilt.bg_offset_y,
                bg_scale: tilt.bg_scale,
                bg_blur_boost: tilt.bg_blur_boost,
                lens_distortion: tilt.lens_distortion,
                lens_vignette: tilt.lens_vignette,
                ..Camera::identity()
            }
        };
        let build = |effect: ZoomEffect| {
            build_scene(
                &project,
                5.0,
                &BuildSceneOptions {
                    camera: Some(camera_for(effect)),
                    use_keyframe_camera: false,
                    spotlight: None,
                },
            )
        };

        // Classic: camera scales, but no parallax, lift, roll or lens anywhere.
        let classic = build(ZoomEffect::Classic);
        let classic_layer =
            find_scene_layer(&classic, &ClipId::from("clip-screen")).expect("screen layer");
        assert_eq!(classic.background.parallax_x, 0.0);
        assert_eq!(classic.background.parallax_scale, 1.0);
        assert!(classic.lens.is_inactive());
        assert_eq!(classic_layer.tilt_z, 0.0);
        assert_eq!(classic_layer.shadow_lift, 0.0);

        // Parallax Depth: background counter-pans + scales + blurs; window shifts
        // the other way and lifts its shadow opposite the lean.
        let parallax = build(ZoomEffect::Dynamic3d);
        let parallax_layer =
            find_scene_layer(&parallax, &ClipId::from("clip-screen")).expect("screen layer");
        assert!(parallax.background.parallax_x < -0.06);
        assert!((parallax.background.parallax_scale - 1.08).abs() < 1e-9);
        assert!(parallax.background.blur_boost > 0.5);
        assert!(parallax.background.blur > classic.background.blur);
        assert!(parallax_layer.tilt_z.abs() > 0.05);
        assert!(parallax_layer.shadow_lift > 0.9);
        assert!(parallax_layer.shadow_offset_x < 0.0);
        assert!(parallax.lens.is_inactive());
        // Window shift moves the placed layer right while the background pans left.
        assert!(parallax_layer.x > classic_layer.x);

        // 3D Stage: strong pitch + perspective + lift, mild background motion.
        let stage = build(ZoomEffect::Tilt3d);
        let stage_layer =
            find_scene_layer(&stage, &ClipId::from("clip-screen")).expect("screen layer");
        assert!(stage_layer.tilt_x.abs() > 0.2);
        assert!(stage_layer.perspective > 0.0);
        assert!(stage_layer.shadow_lift > 0.5);
        assert!(stage.background.parallax_x.abs() < parallax.background.parallax_x.abs());

        // Dolly: roll + upward window drift, background trailing the other way.
        let dolly = build(ZoomEffect::Dolly);
        let dolly_layer =
            find_scene_layer(&dolly, &ClipId::from("clip-screen")).expect("screen layer");
        assert!(dolly_layer.tilt_z.abs() > 0.04);
        assert!(dolly.background.parallax_y > 0.0);
        assert!(dolly_layer.y < classic_layer.y);

        // Lens Focus: only effect with an active lens warp in the scene.
        let lens = build(ZoomEffect::Lens);
        assert!(!lens.lens.is_inactive());
        assert!(lens.lens.distortion > 0.15 && lens.lens.vignette > 0.4);
        assert!(
            (lens.lens.center_x - 960.0).abs() < 1e-9 && (lens.lens.center_y - 540.0).abs() < 1e-9,
            "lens centres on the zoom focus: {:?}",
            lens.lens
        );
        assert!(stage.lens.is_inactive() && dolly.lens.is_inactive());

        // Roll in the tilt projection moves corner points (cursor contract).
        let rolled =
            layout::project_tilt_point_with_roll(960.0, 540.0, 400.0, 0.0, 0.0, 0.0, 0.1, 3000.0);
        assert!((rolled.0 - 1260.0).abs() > 1.0 || (rolled.1 - 540.0).abs() > 1.0);
        assert_eq!(
            layout::project_tilt_point_with_roll(
                960.0, 540.0, 400.0, -120.0, 0.0, 0.0, 0.0, 3000.0
            ),
            (1360.0, 420.0)
        );
    }

    fn camera_focus_project(with_segment: bool) -> Project {
        use ezdit_model::{
            CameraFocusId, CameraFocusSegment, Easing, MaskKeyframe, MaskStyle, Shadow, Track,
            TrackKind,
        };
        let mut project = screen_project(full_transform());
        // The screen sits inside the canvas background with its own margins,
        // corner radius and shadow: the camera must morph into exactly this
        // rect, not the raw canvas.
        project.tracks[0].clips[0].transform = ezdit_model::Transform {
            x: 192.0,
            y: 108.0,
            width: 1536.0,
            height: 864.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 24.0,
        };
        project.tracks[0].clips[0].shadow = Some(Shadow {
            opacity: Some(0.5),
            blur: Some(60.0),
            offset_y: Some(12.0),
        });
        let mut webcam = project.tracks[0].clips[0].clone();
        webcam.id = ClipId::from("clip-webcam");
        webcam.kind = ezdit_model::ClipKind::Webcam;
        webcam.transform = ezdit_model::Transform {
            x: 1512.0,
            y: 672.0,
            width: 360.0,
            height: 360.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 18.0,
        };
        webcam.effects = ezdit_model::ClipEffects::default();
        webcam.mask = Some(MaskStyle {
            shape: ezdit_model::MaskShape::Circle,
            radius: None,
            feather: Some(2.0),
            // Legacy border/shape-transition data: must never reach the scene.
            border_width: Some(8.0),
            border_color: Some("#ffffff".to_owned()),
            keyframes: Some(vec![MaskKeyframe {
                time: 0.0,
                shape: ezdit_model::MaskShape::Square,
                duration: Some(10.0),
                easing: Some(Easing::EaseInOut),
            }]),
        });
        webcam.shadow = Some(Shadow {
            opacity: Some(0.4),
            blur: Some(40.0),
            offset_y: None,
        });
        webcam.frame = None;
        project.tracks.insert(
            0,
            Track {
                id: "track-webcam".into(),
                kind: TrackKind::Video,
                name: "Webcam".into(),
                muted: false,
                locked: false,
                clips: vec![webcam],
                extra: serde_json::Map::new(),
            },
        );
        if with_segment {
            project.camera_focus = vec![CameraFocusSegment {
                id: CameraFocusId::from("cf-1"),
                start: 2.0,
                end: 6.0,
                transition_in: 1.0,
                transition_out: 1.0,
                extra: serde_json::Map::new(),
            }];
        }
        project
    }

    #[test]
    fn camera_focus_envelope_ramps_holds_returns_and_clamps() {
        use ezdit_model::{CameraFocusId, CameraFocusSegment};
        let segment = CameraFocusSegment {
            id: CameraFocusId::from("cf"),
            start: 2.0,
            end: 6.0,
            transition_in: 1.0,
            transition_out: 1.0,
            extra: serde_json::Map::new(),
        };
        let weight = |time| layout::camera_focus_weight(&segment, time);
        assert_eq!(weight(1.0), 0.0, "before the segment");
        assert_eq!(weight(2.0), 0.0, "at the start the camera is still in PiP");
        assert!(
            (weight(2.5) - 0.5).abs() < 1e-9,
            "halfway in: {}",
            weight(2.5)
        );
        assert_eq!(weight(4.0), 1.0, "holds at fullscreen");
        assert!(
            (weight(5.5) - 0.5).abs() < 1e-9,
            "halfway back: {}",
            weight(5.5)
        );
        assert_eq!(weight(6.0), 0.0, "at the end the camera is home again");
        assert_eq!(layout::camera_focus_weight_at(&[], 3.0), 0.0);

        // Ramps longer than the segment clamp proportionally and meet in the middle.
        let short = CameraFocusSegment {
            transition_in: 1.0,
            transition_out: 1.0,
            start: 0.0,
            end: 0.6,
            ..segment
        };
        assert!((layout::camera_focus_weight(&short, 0.15) - 0.5).abs() < 1e-9);
        assert_eq!(layout::camera_focus_weight(&short, 0.3), 1.0);
    }

    #[test]
    fn camera_fullscreen_expands_returns_and_ignores_legacy_mask_data() {
        let project = camera_focus_project(true);
        let plain = camera_focus_project(false);
        let layer_at = |scene: &Scene, id: &str| {
            find_scene_layer(scene, &ClipId::from(id))
                .unwrap_or_else(|| panic!("{id} layer"))
                .clone()
        };

        // p = 0 at the segment start: byte-identical to a project with no segment,
        // the legacy border is forced off and the shape keyframes never evaluate
        // (Circle stays Circle, no morph).
        let at_start = build_scene(&project, 2.0, &BuildSceneOptions::default());
        let plain_start = build_scene(&plain, 2.0, &BuildSceneOptions::default());
        assert_eq!(
            serde_json::to_value(&at_start).expect("scene serialises"),
            serde_json::to_value(&plain_start).expect("scene serialises"),
            "p=0 must be identical to having no camera focus segment"
        );
        let webcam = layer_at(&at_start, "clip-webcam");
        assert_eq!(
            (webcam.x, webcam.y, webcam.width, webcam.height),
            (1512.0, 672.0, 360.0, 360.0)
        );
        assert_eq!(webcam.border_width, 0.0, "webcam borders never render");
        assert_eq!(
            webcam.mask_kind,
            layout::mask_kind_index(ezdit_model::MaskShape::Circle)
        );
        assert_eq!(
            webcam.mask_morph, 0.0,
            "shape transitions are not evaluated"
        );

        // p = 0.5 halfway in: the camera is halfway from its PiP rect to the
        // screen's exact rect (position, size, radius and mask morph all
        // halfway; its own shadow faded by `(1 - p)`, never the screen's) and
        // the screen has shrunk toward the canvas centre
        // (1.0 -> 0.98 at p = 0.5) and faded to half opacity.
        let halfway = build_scene(&project, 2.5, &BuildSceneOptions::default());
        let webcam = layer_at(&halfway, "clip-webcam");
        assert!((webcam.x - 852.0).abs() < 1e-9, "x {}", webcam.x);
        assert!((webcam.y - 390.0).abs() < 1e-9, "y {}", webcam.y);
        assert!((webcam.width - 948.0).abs() < 1e-9, "w {}", webcam.width);
        assert!((webcam.height - 612.0).abs() < 1e-9, "h {}", webcam.height);
        assert!(
            (webcam.radius - 21.0).abs() < 1e-9,
            "radius {}",
            webcam.radius
        );
        assert!((webcam.mask_radius - 21.0).abs() < 1e-9);
        assert!((webcam.mask_morph - 0.5).abs() < 1e-9);
        assert_eq!(
            webcam.mask_next_kind,
            layout::mask_kind_index(ezdit_model::MaskShape::Rounded),
            "the circular PiP mask morphs toward the screen's rounded mask"
        );
        // The webcam's own shadow (0.4) fades by `(1 - p)`; the screen's
        // shadow (0.5 / 60 / 12) is never copied onto it.
        assert!((webcam.shadow_opacity - 0.2).abs() < 1e-9);
        assert_eq!(webcam.shadow_blur, 40.0, "webcam's authored blur is kept");
        assert!((webcam.shadow_offset_y - 7.2).abs() < 1e-9);
        assert_eq!(webcam.shadow_lift, 0.0);
        assert!(
            webcam.is_webcam,
            "webcam layers are flagged for the compositor"
        );
        assert_eq!(webcam.border_width, 0.0);
        let screen = layer_at(&halfway, "clip-screen");
        assert!(!screen.is_webcam, "only webcam clips carry the webcam flag");
        assert!(
            (screen.opacity - 0.5).abs() < 1e-9,
            "screen {}",
            screen.opacity
        );
        assert!((screen.width - 1536.0 * 0.98).abs() < 1e-9);
        assert!((screen.height - 864.0 * 0.98).abs() < 1e-9);
        assert!(
            (screen.x - 207.36).abs() < 1e-9,
            "scaled about centre: x {}",
            screen.x
        );
        assert!(
            (screen.y - 116.64).abs() < 1e-9,
            "scaled about centre: y {}",
            screen.y
        );

        // p = 1: the camera occupies the screen's exact rect, radius and
        // mask, with no shadow at all, and the screen is gone.
        let full = build_scene(&project, 4.0, &BuildSceneOptions::default());
        let webcam = layer_at(&full, "clip-webcam");
        assert_eq!(
            (webcam.x, webcam.y, webcam.width, webcam.height),
            (192.0, 108.0, 1536.0, 864.0),
            "the camera takes the screen's exact place, margins included"
        );
        assert_eq!(webcam.radius, 24.0);
        assert_eq!(webcam.mask_radius, 24.0);
        assert_eq!(webcam.mask_morph, 1.0);
        assert_eq!(
            webcam.mask_next_kind,
            layout::mask_kind_index(ezdit_model::MaskShape::Rounded)
        );
        assert_eq!(
            webcam.shadow_opacity, 0.0,
            "the webcam's shadow fades fully out at full expansion"
        );
        assert_eq!(webcam.shadow_blur, 40.0, "the screen's blur is not copied");
        assert_eq!(webcam.shadow_offset_y, 7.2);
        assert_eq!(webcam.shadow_lift, 0.0);
        assert!(
            find_scene_layer(&full, &ClipId::from("clip-screen")).is_none(),
            "the screen fades fully away at p=1"
        );

        // Halfway back out (t=5.5) mirrors halfway in, and at the segment end
        // (t=6) everything is exactly home: the original PiP corner, the full
        // screen at full opacity.
        let returning = build_scene(&project, 5.5, &BuildSceneOptions::default());
        let webcam = layer_at(&returning, "clip-webcam");
        assert!((webcam.x - 852.0).abs() < 1e-9 && (webcam.width - 948.0).abs() < 1e-9);
        assert!((layer_at(&returning, "clip-screen").opacity - 0.5).abs() < 1e-9);

        let home = build_scene(&project, 6.0, &BuildSceneOptions::default());
        let webcam = layer_at(&home, "clip-webcam");
        assert_eq!(
            (
                webcam.x,
                webcam.y,
                webcam.width,
                webcam.height,
                webcam.radius
            ),
            (1512.0, 672.0, 360.0, 360.0, 18.0),
            "the camera glides back to its exact original PiP rect"
        );
        let screen = layer_at(&home, "clip-screen");
        assert_eq!(screen.opacity, 1.0);
        assert_eq!(
            (screen.x, screen.y, screen.width, screen.height),
            (192.0, 108.0, 1536.0, 864.0)
        );

        // And the legacy border/shape data is ignored at every time, segment or not.
        let plain_late = build_scene(&plain, 3.0, &BuildSceneOptions::default());
        let webcam = layer_at(&plain_late, "clip-webcam");
        assert_eq!(webcam.border_width, 0.0);
        assert_eq!(
            webcam.mask_kind,
            layout::mask_kind_index(ezdit_model::MaskShape::Circle)
        );
        assert_eq!(webcam.mask_morph, 0.0);
    }

    #[test]
    fn camera_focus_without_a_screen_layer_uses_the_padded_canvas_rect() {
        // No active screen/video layer: the camera morphs into the padded
        // canvas rect (50% padding leaves 80% of each axis, centred) with the
        // default 18px corner radius, not the raw canvas edges.
        let mut project = camera_focus_project(true);
        project
            .tracks
            .retain(|track| track.id.as_str() == "track-webcam");
        project.background.padding = Some(50.0);

        let full = build_scene(&project, 4.0, &BuildSceneOptions::default());
        let webcam = find_scene_layer(&full, &ClipId::from("clip-webcam"))
            .expect("webcam layer")
            .clone();
        assert_eq!(
            (webcam.x, webcam.y, webcam.width, webcam.height),
            (192.0, 108.0, 1536.0, 864.0),
            "padded canvas rect at 50% padding"
        );
        assert_eq!(webcam.radius, 18.0);
        assert_eq!(webcam.mask_radius, 18.0);
        assert_eq!(
            webcam.mask_next_kind,
            layout::mask_kind_index(ezdit_model::MaskShape::Rounded)
        );
        assert_eq!(
            webcam.shadow_opacity, 0.0,
            "no default screen shadow is copied onto the webcam either"
        );
    }

    #[test]
    fn camera_focus_without_a_webcam_layer_leaves_the_screen_alone() {
        use ezdit_model::{CameraFocusId, CameraFocusSegment};
        let mut project = screen_project(full_transform());
        let plain = build_scene(&project, 4.0, &BuildSceneOptions::default());
        project.camera_focus = vec![CameraFocusSegment {
            id: CameraFocusId::from("cf-1"),
            start: 2.0,
            end: 6.0,
            transition_in: 1.0,
            transition_out: 1.0,
            extra: serde_json::Map::new(),
        }];
        let focused = build_scene(&project, 4.0, &BuildSceneOptions::default());
        assert_eq!(
            serde_json::to_value(&focused).expect("scene serialises"),
            serde_json::to_value(&plain).expect("scene serialises"),
            "no webcam on screen means no fullscreen spotlight"
        );
    }
}
