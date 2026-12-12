#![forbid(unsafe_code)]

//! Pure auto-edit planning: zoom, camera, cursor path, speed map, keystroke chips, SFX and reframe.
//!
//! Everything here is plain data and deterministic math. A plan can be serialized, diffed and
//! re-sampled without touching the UI or the project store. All coordinates are normalized to the
//! captured surface: `(0, 0)` top-left, `(1, 1)` bottom-right.
//!
//! The editable document types ([`ZoomSegment`], [`KeystrokeChip`], [`CursorStyle`]) live in
//! `ezdit-model` because they are persisted in the project; this crate re-exports them and adds
//! the runtime sampling types.

use serde::{Deserialize, Serialize};

mod auto_zoom;
mod camera;
mod click_effects;
mod cursor;
mod idle_speedup;
mod keystrokes;
mod reframe;
mod sfx;
pub mod types;

pub use auto_zoom::{
    ApplyAutoZoomOptions, AutoZoomApplyResult, AutoZoomError, AutoZoomOptions, AutoZoomSpotlight,
    apply_auto_zoom_to_project, apply_auto_zoom_with_options, build_zoom_segments, plan_auto_zoom,
    zoom_segments_for_clip, zoom_segments_for_clip_with_options,
};
pub use camera::{
    build_camera_keyframes, camera_at, sample_camera_at, sample_camera_into, track_duration,
};
pub use click_effects::{ClickEffectOptions, build_click_effects};
pub use cursor::{
    CursorBlurOptions, CursorOptions, CursorOverlay, CursorOverlayOptions,
    DEFAULT_CURSOR_IDLE_HIDE_SECS, build_cursor_path, cursor_appearance, cursor_appearance_size,
    cursor_motion_blur, cursor_motion_blur_into, cursor_shape_at, sample_cursor,
    sample_cursor_value,
};
pub use idle_speedup::{
    SpeechRange, SpeedupOptions, VadOptions, create_speed_map, detect_speech_ranges,
    plan_speed_map, plan_speed_segments,
};
pub use keystrokes::{
    KeystrokeGenerateOptions, KeystrokeGenerateResult, KeystrokeOptions, MIN_KEYSTROKE_DURATION,
    SMART_BURST_MIN_KEYS, SMART_BURST_WINDOW_SECS, SMART_ISOLATED_QUIET_SECS,
    apply_keystrokes_from_telemetry, build_keystroke_chips, clear_keystrokes_for_clip,
    describe_modifiers, describe_modifiers_for, normalize_chip, plan_keystroke_blocks,
};
pub use reframe::{
    REFRAME_DAMPING, REFRAME_MASS, REFRAME_STIFFNESS, ReframeOptions, fit_bounds_inside,
    plan_reframe, reframe_bounds_for_canvas, reframe_rect, reframe_size, sample_reframe,
};
pub use sfx::{
    ClickSfxHit, SFX_CLICK_ASSET_ID, SFX_CLICK_SECONDS, SFX_DEFAULT_GAIN, SFX_KEYS_TRACK_ID,
    SFX_KEYS_TRACK_NAME, SFX_TRACK_ID, SFX_TRACK_NAME, SFX_TYPING_ASSET_ID, SFX_TYPING_BED_SECONDS,
    SfxGenerateResult, SfxPlan, SfxPlanOptions, TypingSfxBurst, apply_sfx_from_telemetry,
    clear_sfx_for_clip, is_typing_sound_key, plan_sfx, source_interval_visible,
    source_time_to_timeline,
};
pub use types::{
    Bounds, CAMERA_SPRING, CameraKeyframe, CameraPose, CameraSpotlightState, CameraState,
    ClickEffect, CursorAppearance, CursorBlur, CursorOverlaySample, CursorPath, CursorSample,
    PAN_SPRING, Point, REFRAME_SPRING, ShapeSample, ZoomPlan,
};

pub use ezdit_model::{
    CursorStyle as CursorTheme, KeystrokeChip as Keystroke, KeystrokeKind, KeystrokeOverlayStyle,
    KeystrokePosition, ZoomEase as ZoomEasing, ZoomFocus as ZoomFocusPoint,
    ZoomFocusMode as FocusMode, ZoomSegment as ZoomBlock, ZoomSpotlight as SpotlightStyle,
};

/// A speech range, either a `[start, end]` tuple or a `{ start, end }` object.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpeechSpan {
    /// Tuple form.
    Tuple(f64, f64),
    /// Object form.
    Object {
        /// Speech start in seconds.
        start: f64,
        /// Speech end in seconds.
        end: f64,
    },
}

impl SpeechSpan {
    /// Returns `(start, end)`.
    #[must_use]
    pub fn range(self) -> (f64, f64) {
        match self {
            Self::Tuple(start, end) | Self::Object { start, end } => (start, end),
        }
    }
}

/// One constant-speed segment of the output timeline.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedSegment {
    pub id: String,
    pub start: f64,
    pub end: f64,
    pub speed: f64,
    pub ramp_in: f64,
    pub ramp_out: f64,
}

/// Pure source-time ↔ output-time mapping.
///
/// `source_to_output` is monotonic; `output_to_source` inverts it. Preview, export and audio all
/// use the same map so they never drift.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedMap {
    pub segments: Vec<SpeedSegment>,
    pub total_duration: f64,
    pub output_duration: f64,
}

impl SpeedMap {
    // The query methods live in `idle_speedup`, next to the integrator they use.
}

/// A reframe crop keyframe.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReframeKeyframe {
    /// Source time in seconds.
    pub t: f64,
    /// Crop centre, normalized.
    pub cx: f64,
    /// Crop centre, normalized.
    pub cy: f64,
    /// Crop size, normalized.
    pub w: f64,
    /// Crop size, normalized.
    pub h: f64,
}
