//! Layout math: cover mapping, padding, masks, device frames, crossfades and placement.
//!
//! These functions are the single source of truth shared by the preview, the exporter and the
//! selection handles. They are pure and allocation-free so they can run per frame.

use ezdit_core::{AssetId, ClipId};
use ezdit_model::{
    Clip, ClipKind, CropRect, DeviceFrameKind, MaskShape, MaskStyle, Project, Track, TrackKind,
};
use serde::Serialize;

use crate::math::{
    EPSILON, Interpolation, apply_easing, clamp, evaluate_keyframes, smoothstep, write_camera,
};
use crate::{Camera, ClipPlacement, Scene, SceneLayer, SceneSpotlight};

/// A normalized texture rectangle.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UvRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Object-fit cover mapping for a texture inside a (possibly cropped) box.
pub fn write_cover_uv(
    out: &mut UvRect,
    texture_width: f64,
    texture_height: f64,
    box_width: f64,
    box_height: f64,
    crop: Option<&CropRect>,
) -> UvRect {
    if !texture_width.is_finite()
        || !texture_height.is_finite()
        || texture_width <= 0.0
        || texture_height <= 0.0
        || box_width <= 0.0
        || box_height <= 0.0
    {
        *out = UvRect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        };
        return *out;
    }

    let box_aspect = box_width / box_height;
    let texture_aspect = texture_width / texture_height;
    let mut visible_width = 1.0;
    let mut visible_height = 1.0;
    if box_aspect > texture_aspect {
        visible_height = texture_aspect / box_aspect;
    } else if box_aspect < texture_aspect {
        visible_width = box_aspect / texture_aspect;
    }

    let mut x = (1.0 - visible_width) / 2.0;
    let mut y = (1.0 - visible_height) / 2.0;
    let mut width = visible_width;
    let mut height = visible_height;

    if let Some(crop) = crop {
        let cx = clamp(crop.x, 0.0, 1.0);
        let cy = clamp(crop.y, 0.0, 1.0);
        let cw = clamp(crop.width, 0.0, 1.0 - cx);
        let ch = clamp(crop.height, 0.0, 1.0 - cy);
        if cw > EPSILON && ch > EPSILON {
            x = cx + x * cw;
            y = cy + y * ch;
            width *= cw;
            height *= ch;
        }
    }

    *out = UvRect {
        x,
        y,
        width,
        height,
    };
    *out
}

/// Allocating convenience wrapper around [`write_cover_uv`] for tests and one-off callers.
#[must_use]
pub fn fit_cover_uv(
    texture_width: f64,
    texture_height: f64,
    box_width: f64,
    box_height: f64,
    crop: Option<&CropRect>,
) -> UvRect {
    let mut out = UvRect::default();
    write_cover_uv(
        &mut out,
        texture_width,
        texture_height,
        box_width,
        box_height,
        crop,
    )
}

/// Composition padding: `50` leaves 80 % of each axis (Screen Studio convention).
#[must_use]
pub fn padding_scale(padding: Option<f64>) -> f64 {
    match padding {
        Some(padding) if padding.is_finite() => 1.0 - (clamp(padding, 0.0, 100.0) / 100.0) * 0.4,
        _ => 1.0,
    }
}

/// Index of an animated gradient preset, `-1` when none is active.
#[must_use]
pub fn background_preset_index(preset: Option<ezdit_model::GradientPreset>) -> i32 {
    use ezdit_model::GradientPreset::{Aurora, Mesh, Plasma, Silk, Sunset, Waves};
    match preset {
        Some(Aurora) => 0,
        Some(Mesh) => 1,
        Some(Waves) => 2,
        Some(Plasma) => 3,
        Some(Sunset) => 4,
        Some(Silk) => 5,
        None => -1,
    }
}

/// Numeric shader id for a mask shape.
#[must_use]
pub fn mask_kind_index(shape: MaskShape) -> u8 {
    match shape {
        MaskShape::Rounded => 0,
        MaskShape::Circle => 1,
        MaskShape::Square => 2,
        MaskShape::Rectangle => 3,
        MaskShape::Full => 4,
    }
}

/// Numeric shader id for a device frame, `0` when the clip has none.
#[must_use]
pub fn device_frame_index(kind: Option<DeviceFrameKind>) -> u8 {
    match kind {
        None => 0,
        Some(DeviceFrameKind::Macos) => 1,
        Some(DeviceFrameKind::Browser) => 2,
        Some(DeviceFrameKind::Laptop) => 3,
        Some(DeviceFrameKind::Phone) => 4,
    }
}

/// Bezel thickness in project pixels, proportional to the layer size.
#[must_use]
pub fn frame_pad_for(kind: Option<DeviceFrameKind>, width: f64, height: f64) -> f64 {
    let Some(kind) = kind else {
        return 0.0;
    };
    let short_side = width.min(height);
    let factor = match kind {
        DeviceFrameKind::Phone => 0.075,
        DeviceFrameKind::Laptop => 0.06,
        DeviceFrameKind::Macos | DeviceFrameKind::Browser => 0.045,
    };
    (short_side * factor).max(6.0)
}

/// A current/previous mask shape pair plus a morph blend in `0..=1`.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskResolution {
    pub shape: MaskShape,
    pub previous: MaskShape,
    pub morph: f64,
}

impl Default for MaskResolution {
    fn default() -> Self {
        Self {
            shape: MaskShape::Rounded,
            previous: MaskShape::Rounded,
            morph: 0.0,
        }
    }
}

/// Resolves mask shape keyframes into a current/previous pair plus a morph.
pub fn write_mask_resolution(
    out: &mut MaskResolution,
    style: Option<&MaskStyle>,
    time: f64,
) -> MaskResolution {
    let Some(style) = style else {
        *out = MaskResolution::default();
        return *out;
    };
    out.shape = style.shape;
    out.previous = style.shape;
    out.morph = 0.0;

    let Some(frames) = style.keyframes.as_deref() else {
        return *out;
    };
    if frames.is_empty() {
        return *out;
    }

    let mut previous_shape = style.shape;
    for frame in frames {
        let duration = frame.duration.unwrap_or(0.4).max(0.0);
        if time < frame.time {
            out.shape = previous_shape;
            out.previous = previous_shape;
            out.morph = 0.0;
            return *out;
        }
        if duration > EPSILON && time < frame.time + duration {
            out.previous = previous_shape;
            out.shape = frame.shape;
            out.morph = apply_easing(frame.easing, (time - frame.time) / duration);
            return *out;
        }
        previous_shape = frame.shape;
    }

    out.shape = previous_shape;
    out.previous = previous_shape;
    out.morph = 0.0;
    *out
}

/// Screen-space spotlight derived from the active zoom segment.
///
/// `radius` is a fraction of the visible viewport's short side and `feather` a fraction of that
/// radius; both map to canvas pixels here.
#[allow(clippy::too_many_arguments)]
pub fn write_spotlight(
    target: &mut SceneSpotlight,
    spotlight: Option<&ZoomSpotlightSample>,
    camera: &Camera,
    canvas_width: f64,
    canvas_height: f64,
    focus_x: f64,
    focus_y: f64,
) {
    target.enabled = false;
    target.center_x = canvas_width / 2.0;
    target.center_y = canvas_height / 2.0;
    target.radius = 0.0;
    target.feather = 0.0;
    target.dim = 0.0;
    let Some(spotlight) = spotlight else {
        return;
    };

    let dim = clamp(spotlight.intensity, 0.0, 1.0);
    if dim <= 0.001 {
        return;
    }

    let short_side = canvas_width.min(canvas_height);
    let radius = clamp(spotlight.radius, 0.0, 1.0) * short_side;
    if radius <= 0.5 {
        return;
    }

    target.enabled = true;
    target.center_x = canvas_width / 2.0 + (focus_x - camera.center_x) * camera.scale;
    target.center_y = canvas_height / 2.0 + (focus_y - camera.center_y) * camera.scale;
    target.radius = radius;
    target.feather = (clamp(spotlight.feather, 0.0, 1.0) * radius).max(0.5);
    target.dim = dim;
}

/// Projects a layer-plane offset through the 3D perspective tilt about the layer centre.
///
/// `(dx, dy)` is the offset from the centre *after* the layer's 2D rotation, in layer pixels —
/// exactly the order the clip shader applies (rotate, then tilt). Yaw is applied first, then
/// pitch, then the homography division `w = 1 - z / perspective` (`perspective <= 0` disables
/// it). The identical math runs in WGSL (`layer.wgsl`) and here, so cursor points mapped through
/// this function land on the exact pixels the shader drew.
#[must_use]
pub fn project_tilt_point(
    center_x: f64,
    center_y: f64,
    dx: f64,
    dy: f64,
    pitch: f64,
    yaw: f64,
    perspective: f64,
) -> (f64, f64) {
    if pitch == 0.0 && yaw == 0.0 {
        return (center_x + dx, center_y + dy);
    }
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    let x1 = dx * cos_yaw;
    let z1 = -dx * sin_yaw;
    let y2 = dy * cos_pitch - z1 * sin_pitch;
    let z2 = dy * sin_pitch + z1 * cos_pitch;
    let w = if perspective > EPSILON {
        (1.0 - z2 / perspective).max(0.2)
    } else {
        1.0
    };
    (center_x + x1 / w, center_y + y2 / w)
}

/// Minimal spotlight input resolved from a zoom segment.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZoomSpotlightSample {
    pub intensity: f64,
    pub radius: f64,
    pub feather: f64,
}

/// A crossfade window between two neighbouring clips.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossfadeWindow {
    pub start: f64,
    pub end: f64,
    pub duration: f64,
}

/// Resolves the crossfade between two neighbours.
///
/// `clip.crossfade` is an explicit overlap; legacy projects get a centred window from matching
/// `video_fade_out`/`video_fade_in` values when the clips touch.
#[must_use]
pub fn crossfade_window(previous: &Clip, next: &Clip) -> Option<CrossfadeWindow> {
    let overlap = previous.start + previous.duration - next.start;
    let declared = next.crossfade.unwrap_or(0.0);
    if declared > EPSILON && overlap > EPSILON {
        let duration = declared
            .min(overlap)
            .min(previous.duration)
            .min(next.duration);
        if duration > EPSILON {
            let end = previous.start + previous.duration;
            return Some(CrossfadeWindow {
                start: end - duration,
                end,
                duration,
            });
        }
    }

    if overlap.abs() <= 1e-4 {
        let duration = previous
            .video_fade_out
            .min(next.video_fade_in)
            .min(previous.duration * 0.5)
            .min(next.duration * 0.5);
        if duration > EPSILON {
            let cut = next.start;
            return Some(CrossfadeWindow {
                start: cut - duration / 2.0,
                end: cut + duration / 2.0,
                duration,
            });
        }
    }
    None
}

/// Length of the crossfade between two neighbours, `0` when they hard-cut.
#[must_use]
pub fn crossfade_duration(previous: &Clip, next: &Clip) -> f64 {
    crossfade_window(previous, next).map_or(0.0, |window| window.duration)
}

fn neighbour<'a>(track: &'a Track, clip: &Clip, offset: isize) -> Option<&'a Clip> {
    let index = track
        .clips
        .iter()
        .position(|candidate| candidate.id == clip.id)?;
    let target = index.checked_add_signed(offset)?;
    track.clips.get(target)
}

/// Opacity of a clip at `time`, including the shared crossfade windows.
///
/// A crossfade extends each clip by half its duration on both sides of the cut, so clips stay
/// visible outside their nominal range while blending.
#[must_use]
pub fn clip_alpha_at(track: &Track, clip: &Clip, time: f64) -> f64 {
    let start = clip.start;
    let end = start + clip.duration;
    let mut visible = time >= start - EPSILON && time < end;
    let mut alpha = 1.0;

    if let Some(previous) = neighbour(track, clip, -1)
        && let Some(window) = crossfade_window(previous, clip)
    {
        if time >= window.start && time < window.end {
            alpha *= smoothstep(window.start, window.end, time);
            visible = true;
        } else if time < start {
            visible = false;
        }
    }

    if let Some(next) = neighbour(track, clip, 1) {
        if let Some(window) = crossfade_window(clip, next) {
            if time >= window.start && time < window.end {
                alpha *= 1.0 - smoothstep(window.start, window.end, time);
                visible = true;
            } else if time >= end {
                visible = false;
            }
        } else if time >= end {
            visible = false;
        }
    }

    if visible { clamp(alpha, 0.0, 1.0) } else { 0.0 }
}

/// Full-frame fade from/to black contributed by a clip (crossfades excluded).
#[must_use]
pub fn clip_blackout_at(track: &Track, clip: &Clip, time: f64) -> f64 {
    let start = clip.start;
    let end = start + clip.duration;
    if time < start || time >= end {
        return 0.0;
    }

    let mut blackout: f64 = 0.0;
    let previous_crossfade =
        neighbour(track, clip, -1).and_then(|previous| crossfade_window(previous, clip));
    if previous_crossfade.is_none() && clip.video_fade_in > EPSILON {
        blackout = blackout.max(1.0 - smoothstep(start, start + clip.video_fade_in, time));
    }

    let next_crossfade = neighbour(track, clip, 1).and_then(|next| crossfade_window(clip, next));
    if next_crossfade.is_none() && clip.video_fade_out > EPSILON {
        blackout = blackout.max(smoothstep(end - clip.video_fade_out, end, time));
    }

    blackout
}

/// Top-most active clip whose keyframes drive the screen camera.
#[must_use]
pub fn select_camera_clip(project: &Project, time: f64) -> Option<&Clip> {
    for track in &project.tracks {
        if track.kind != TrackKind::Video || track.muted {
            continue;
        }
        for clip in &track.clips {
            // A webcam bubble's own keyframes move the bubble, never the screen camera.
            if clip.kind == ClipKind::Webcam {
                continue;
            }
            let keys = &clip.keyframes;
            if keys.scale.is_none() && keys.x.is_none() && keys.y.is_none() {
                continue;
            }
            if clip_alpha_at(track, clip, time) > 0.0 {
                return Some(clip);
            }
        }
    }
    None
}

/// Writes the background for `time` into `scene.background` without allocating.
pub(crate) fn write_background(scene: &mut Scene, project: &Project, time: f64) {
    let background = &project.background;
    let target = &mut scene.background;
    target.kind = background.kind;
    crate::assign_string(&mut target.from, &background.from);
    crate::assign_string(&mut target.to, &background.to);
    target.angle = background.angle * std::f64::consts::PI / 180.0;
    target.preset = background_preset_index(background.preset);
    target.radial = background.gradient == Some(ezdit_model::GradientMode::Radial);
    let is_media = matches!(
        background.kind,
        ezdit_model::BackgroundType::Image | ezdit_model::BackgroundType::Video
    );
    if is_media {
        assign_option_asset(
            &mut target.asset_id,
            background
                .asset_id
                .as_ref()
                .map(|id| id.as_str())
                .or(background.url.as_deref()),
        );
    } else if target.asset_id.is_some() {
        target.asset_id = None;
    }
    target.source_time = match (background.kind, background.duration) {
        (ezdit_model::BackgroundType::Video, Some(duration)) if duration > 0.0 => time % duration,
        _ => 0.0,
    };
    target.blur = clamp(background.blur, 0.0, 100.0);
}

/// Project-space placement for one clip: transform (with keyframes), composition padding, then
/// the camera.
///
/// `apply_camera` is `false` for overlays pinned to canvas coordinates (the webcam bubble): they
/// keep their configured corner, size and position while the screen recording zooms and pans.
///
/// Returns the total scale applied to the clip (keyframe scale × padding × camera).
#[allow(clippy::too_many_arguments)]
pub fn write_placement(
    out: &mut ClipPlacement,
    clip: &Clip,
    time: f64,
    use_keyframes: bool,
    padding: Option<f64>,
    camera: &Camera,
    canvas_width: f64,
    canvas_height: f64,
    apply_camera: bool,
) -> f64 {
    let transform = &clip.transform;
    let base_scale = if use_keyframes && clip.keyframes.scale.is_some() {
        evaluate_keyframes(
            clip.keyframes.scale.as_deref(),
            time,
            transform.scale,
            Interpolation::Log,
        )
        .max(EPSILON)
    } else {
        transform.scale
    };

    let top_left_x = if use_keyframes && clip.keyframes.x.is_some() {
        evaluate_keyframes(
            clip.keyframes.x.as_deref(),
            time,
            transform.x,
            Interpolation::Linear,
        )
    } else {
        transform.x
    };
    let top_left_y = if use_keyframes && clip.keyframes.y.is_some() {
        evaluate_keyframes(
            clip.keyframes.y.as_deref(),
            time,
            transform.y,
            Interpolation::Linear,
        )
    } else {
        transform.y
    };

    let width = (transform.width * base_scale).max(1.0);
    let height = (transform.height * base_scale).max(1.0);
    let center_x = top_left_x + transform.width / 2.0;
    let center_y = top_left_y + transform.height / 2.0;

    out.x = center_x - width / 2.0;
    out.y = center_y - height / 2.0;
    out.width = width;
    out.height = height;
    out.rotation = transform.rotation * std::f64::consts::PI / 180.0;
    out.opacity = clamp(transform.opacity, 0.0, 1.0);
    out.radius = (transform.radius * base_scale).max(0.0);

    // Padding scales the content around the canvas centre before the camera.
    let pad = padding_scale(padding);
    if pad != 1.0 {
        let pivot_x = canvas_width / 2.0;
        let pivot_y = canvas_height / 2.0;
        out.x = pivot_x + (out.x - pivot_x) * pad;
        out.y = pivot_y + (out.y - pivot_y) * pad;
        out.width *= pad;
        out.height *= pad;
        out.radius *= pad;
    }

    if !apply_camera {
        return base_scale * pad;
    }

    // Camera: zoom around the focus point, keeping the canvas centre fixed.
    let camera_scale = camera.scale;
    let layer_center_x = out.x + out.width / 2.0;
    let layer_center_y = out.y + out.height / 2.0;
    let mapped_x = canvas_width / 2.0 + (layer_center_x - camera.center_x) * camera_scale;
    let mapped_y = canvas_height / 2.0 + (layer_center_y - camera.center_y) * camera_scale;
    out.width *= camera_scale;
    out.height *= camera_scale;
    out.x = mapped_x - out.width / 2.0;
    out.y = mapped_y - out.height / 2.0;
    out.radius *= camera_scale;

    base_scale * pad * camera_scale
}

/// Fills one pooled layer slot for a visible clip.
#[allow(clippy::too_many_arguments)]
pub fn write_layer(
    layer: &mut SceneLayer,
    clip: &Clip,
    time: f64,
    use_keyframes: bool,
    padding: Option<f64>,
    camera: &Camera,
    canvas_width: f64,
    canvas_height: f64,
    mask_scratch: &mut MaskResolution,
    apply_camera: bool,
) {
    let mut placement = ClipPlacement::default();
    let transform_scale = write_placement(
        &mut placement,
        clip,
        time,
        use_keyframes,
        padding,
        camera,
        canvas_width,
        canvas_height,
        apply_camera,
    );
    layer.x = placement.x;
    layer.y = placement.y;
    layer.width = placement.width;
    layer.height = placement.height;
    layer.rotation = placement.rotation;
    layer.radius = placement.radius;
    layer.opacity = placement.opacity;

    assign_clip_id(&mut layer.id, &clip.id);
    assign_asset_id(
        &mut layer.asset_id,
        clip.media_id
            .as_ref()
            .map_or(clip.id.as_str(), |id| id.as_str()),
    );
    layer.source_time = if clip.kind == ClipKind::Image {
        0.0
    } else {
        ezdit_model::Project::timeline_to_source(clip, time).max(0.0)
    };
    let (crop_x, crop_y, crop_width, crop_height) =
        clip.crop.as_ref().map_or((0.0, 0.0, 1.0, 1.0), |crop| {
            (
                clamp(crop.x, 0.0, 1.0),
                clamp(crop.y, 0.0, 1.0),
                clamp(crop.width, 0.0, 1.0),
                clamp(crop.height, 0.0, 1.0),
            )
        });
    layer.crop_x = crop_x;
    layer.crop_y = crop_y;
    layer.crop_width = crop_width;
    layer.crop_height = crop_height;

    let short_side = layer.width.min(layer.height);
    layer.shadow_opacity = clamp(
        clip.shadow.and_then(|s| s.opacity).unwrap_or(0.35),
        0.0,
        1.0,
    );
    layer.shadow_blur = clip
        .shadow
        .and_then(|s| s.blur)
        .unwrap_or_else(|| (short_side * 0.06).min(80.0))
        .max(0.0);
    layer.shadow_offset_y = clip
        .shadow
        .and_then(|s| s.offset_y)
        .unwrap_or(short_side * 0.02);

    let resolution = write_mask_resolution(mask_scratch, clip.mask.as_ref(), time);
    layer.mask_kind = mask_kind_index(resolution.shape);
    layer.mask_next_kind = mask_kind_index(resolution.previous);
    layer.mask_morph = resolution.morph;
    layer.mask_radius = match clip.mask.as_ref().and_then(|mask| mask.radius) {
        Some(radius) => radius * transform_scale,
        None if resolution.shape == MaskShape::Square => short_side * 0.18,
        None => layer.radius,
    };
    layer.mask_feather = ((clip
        .mask
        .as_ref()
        .and_then(|mask| mask.feather)
        .unwrap_or(1.5))
        * transform_scale)
        .max(0.75);
    layer.border_width = (clip
        .mask
        .as_ref()
        .and_then(|mask| mask.border_width)
        .unwrap_or(0.0)
        * transform_scale)
        .max(0.0);
    crate::assign_string(
        &mut layer.border_color,
        clip.mask
            .as_ref()
            .and_then(|mask| mask.border_color.as_deref())
            .unwrap_or("#ffffff"),
    );
    layer.frame = device_frame_index(clip.frame.as_ref().map(|frame| frame.kind));
    layer.frame_pad = frame_pad_for(
        clip.frame.as_ref().map(|frame| frame.kind),
        layer.width,
        layer.height,
    );
    crate::assign_string(
        &mut layer.frame_color,
        clip.frame
            .as_ref()
            .and_then(|frame| frame.color.as_deref())
            .unwrap_or("#0b0f14"),
    );
    // Webcam background blur: the segmentation matte is requested only for
    // blur (never a transparent cutout). Legacy `matte: true` documents map
    // onto blur via `background_blur_enabled`.
    let blur = clip.kind == ClipKind::Webcam && clip.effects.background_blur_enabled();
    layer.matte = blur;
    layer.background_blur = blur;
    layer.background_blur_strength = clamp(clip.effects.background_blur_strength_value(), 0.0, 1.0);
    layer.matte_softness = clamp(clip.effects.matte_softness.unwrap_or(0.35), 0.0, 1.0);
    layer.cursor_style = clip.effects.cursor_style.unwrap_or_default();
    layer.cursor_size = clamp(clip.effects.cursor_size.unwrap_or(1.0), 0.2, 4.0);
    // 3D zoom tilt rides on the camera, so pinned overlays (webcam bubble) stay flat.
    if apply_camera {
        layer.tilt_x = camera.tilt_x;
        layer.tilt_y = camera.tilt_y;
        let long_side = layer.width.max(layer.height);
        layer.perspective = if camera.perspective > EPSILON && long_side > EPSILON {
            camera.perspective * long_side
        } else {
            0.0
        };
    } else {
        layer.tilt_x = 0.0;
        layer.tilt_y = 0.0;
        layer.perspective = 0.0;
    }
}

fn assign_clip_id(target: &mut ClipId, source: &ClipId) {
    if target != source {
        *target = source.clone();
    }
}

fn assign_asset_id(target: &mut AssetId, source: &str) {
    if target.as_str() != source {
        *target = AssetId::from(source);
    }
}

fn assign_option_asset(target: &mut Option<AssetId>, source: Option<&str>) {
    match (target.as_mut(), source) {
        (Some(slot), Some(source)) => assign_asset_id(slot, source),
        (Some(_), None) => *target = None,
        (None, Some(source)) => *target = Some(AssetId::from(source)),
        (None, None) => {}
    }
}

/// Copies the placed rectangle out of a rendered layer, for selection handles and snapping.
pub fn write_scene_layer_placement(out: &mut ClipPlacement, layer: &SceneLayer) {
    out.x = layer.x;
    out.y = layer.y;
    out.width = layer.width;
    out.height = layer.height;
    out.rotation = layer.rotation;
    out.radius = layer.radius;
    out.opacity = layer.opacity;
}

/// The camera focus point resolved for one frame, used by the spotlight pass.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraResolution {
    pub focus_x: f64,
    pub focus_y: f64,
}

/// Resolves the camera for one frame into `camera`.
///
/// Priority: explicit camera, keyframed clip, identity. Zoom segments are sampled by
/// `ezdit-autoedit` and passed in through [`crate::BuildSceneOptions::camera`] together with
/// [`crate::BuildSceneOptions::spotlight`], so this crate never depends on the auto-edit planner.
pub(crate) fn resolve_camera(
    camera: &mut Camera,
    project: &Project,
    time: f64,
    options: &crate::BuildSceneOptions,
    source: Option<&Clip>,
    canvas_width: f64,
    canvas_height: f64,
) -> CameraResolution {
    camera.tilt_x = 0.0;
    camera.tilt_y = 0.0;
    camera.perspective = 0.0;
    if let Some(source) = options.camera {
        camera.scale = source.scale.max(EPSILON);
        camera.center_x = source.center_x;
        camera.center_y = source.center_y;
        camera.velocity_x = source.velocity_x;
        camera.velocity_y = source.velocity_y;
        camera.velocity_scale = source.velocity_scale;
        camera.tilt_x = source.tilt_x;
        camera.tilt_y = source.tilt_y;
        camera.perspective = source.perspective;
        return CameraResolution {
            focus_x: source.center_x,
            focus_y: source.center_y,
        };
    }

    if !options.use_keyframe_camera {
        write_camera(camera, None, time, canvas_width, canvas_height, None);
        return CameraResolution {
            focus_x: camera.center_x,
            focus_y: camera.center_y,
        };
    }

    let frame_seconds = 1.0 / project.canvas.fps.max(1.0);
    let previous_time = if time > 0.0 {
        Some((time - frame_seconds).max(0.0))
    } else {
        None
    };
    write_camera(
        camera,
        source.map(|clip| &clip.keyframes),
        time,
        canvas_width,
        canvas_height,
        previous_time,
    );
    CameraResolution {
        focus_x: camera.center_x,
        focus_y: camera.center_y,
    }
}
