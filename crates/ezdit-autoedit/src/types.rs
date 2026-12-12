//! Value types and motion primitives shared by the auto-edit planners.
//!
//! Everything in this module is plain data plus deterministic math. Coordinates are normalized to
//! the captured surface: `(0, 0)` top-left, `(1, 1)` bottom-right, times in seconds.

use ezdit_core::{ClipId, CursorShape, MouseButton};
use ezdit_model::{ZoomEffect, ZoomSegment};
use serde::{Deserialize, Serialize};

/// A normalized 2D point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    /// Horizontal normalized position.
    pub x: f64,
    /// Vertical normalized position.
    pub y: f64,
}

/// A normalized axis-aligned rectangle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

/// A camera pose: zoom factor and normalized viewport centre.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraPose {
    /// Zoom factor, `1` shows the whole frame.
    pub scale: f64,
    /// Normalized horizontal centre.
    pub cx: f64,
    /// Normalized vertical centre.
    pub cy: f64,
}

impl Default for CameraPose {
    fn default() -> Self {
        Self {
            scale: 1.0,
            cx: 0.5,
            cy: 0.5,
        }
    }
}

fn is_classic_zoom_effect(effect: &ZoomEffect) -> bool {
    *effect == ZoomEffect::Classic
}

/// A sampled camera keyframe in source seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraKeyframe {
    /// Source time in seconds.
    pub t: f64,
    /// Zoom factor.
    pub scale: f64,
    /// Normalized horizontal centre.
    pub cx: f64,
    /// Normalized vertical centre.
    pub cy: f64,
}

/// Spotlight state sampled for one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSpotlightState {
    /// `0..1`, already multiplied by the zoom envelope.
    pub intensity: f64,
    /// Radius as a fraction of the viewport's short side.
    pub radius: f64,
    /// Edge softness, `0..1` of the radius.
    pub feather: f64,
}

fn default_bg_scale() -> f64 {
    1.0
}

/// Full camera sample, including pan velocity and spotlight, for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraState {
    /// Zoom factor.
    pub scale: f64,
    /// Normalized horizontal centre.
    pub cx: f64,
    /// Normalized vertical centre.
    pub cy: f64,
    /// Pan speed in normalized units per second.
    pub velocity: f64,
    /// Spotlight state.
    pub spotlight: CameraSpotlightState,
    /// Resolved zoom effect for the active segment (override, else the plan default).
    /// Omitted from JSON while classic/flat, keeping pre-effect payloads byte-identical.
    #[serde(default, skip_serializing_if = "is_classic_zoom_effect")]
    pub effect: ZoomEffect,
    /// Eased zoom envelope (`0` at 1×, `1` fully zoomed) that drives the tilt.
    /// Session-only: recomputed by `camera_at` every frame, never persisted.
    #[serde(skip)]
    pub weight: f64,
    /// Perspective pitch in radians about the screen centre.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_x: f64,
    /// Perspective yaw in radians about the screen centre.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_y: f64,
    /// Perspective distance as a multiple of the layer's long side; `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub perspective: f64,
    /// Z-roll in radians (applied in-plane before pitch/yaw); `0` = flat.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tilt_z: f64,
    /// Window shift toward the focus as a fraction of the canvas size.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_offset_x: f64,
    /// Vertical window shift as a fraction of the canvas height.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_offset_y: f64,
    /// Window depth lift in `0..=1`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub window_lift: f64,
    /// Drop-shadow shift opposite the tilt, as a fraction of the layer's short side.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_x: f64,
    /// Vertical drop-shadow shift, as a fraction of the layer's short side.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_y: f64,
    /// Shadow depth boost in `0..=1`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_lift: f64,
    /// Background counter-parallax offset in UV units.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub bg_offset_x: f64,
    /// Vertical background counter-parallax offset in UV units.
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

impl Default for CameraState {
    fn default() -> Self {
        Self {
            scale: 1.0,
            cx: 0.5,
            cy: 0.5,
            velocity: 0.0,
            spotlight: CameraSpotlightState::default(),
            effect: ZoomEffect::Classic,
            weight: 0.0,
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
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

fn is_one_f64(value: &f64) -> bool {
    *value == 1.0
}

/// The full result of auto-zoom planning.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomPlan {
    /// Project-wide default zoom effect for segments without their own override.
    #[serde(default, skip_serializing_if = "is_classic_zoom_effect")]
    pub default_effect: ZoomEffect,
    /// Authoring regions, sorted and non-overlapping.
    pub segments: Vec<ZoomSegment>,
    /// Sampled camera, ready for preview and export.
    pub keyframes: Vec<CameraKeyframe>,
    /// Content duration the plan was built for.
    pub duration: f64,
    /// Smoothed cursor used by `auto` focus segments; not persisted with the plan.
    #[serde(skip)]
    pub cursor: CursorPath,
}

/// One sampled cursor position.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorSample {
    /// Normalized horizontal position.
    pub x: f64,
    /// Normalized vertical position.
    pub y: f64,
    /// Spring velocity in normalized units per second.
    pub vx: f64,
    /// Spring velocity in normalized units per second.
    pub vy: f64,
    /// Isotropic speed in normalized units per second.
    pub speed: f64,
    /// Whether the cursor should be drawn.
    pub visible: bool,
    /// Semantic cursor shape.
    pub shape: CursorShape,
}

impl Default for CursorSample {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            vx: 0.0,
            vy: 0.0,
            speed: 0.0,
            visible: false,
            shape: CursorShape::Arrow,
        }
    }
}

/// One click effect on the cursor path.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClickEffect {
    /// Press time in source seconds.
    pub t: f64,
    /// Normalized horizontal position.
    pub x: f64,
    /// Normalized vertical position.
    pub y: f64,
    /// Button involved.
    pub button: MouseButton,
    /// Squash amplitude, `0..1`.
    pub squash: f64,
    /// Squash duration in seconds.
    pub squash_duration: f64,
    /// Ring duration in seconds.
    pub ring_duration: f64,
    /// Release time when a matching `up` event exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_t: Option<f64>,
}

/// Directional blur values suggested by pointer speed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorBlur {
    /// Whether blur is visible at all.
    pub active: bool,
    /// Direction of travel in radians, `0` = right, positive = down.
    pub angle: f64,
    /// Suggested blur length in normalized units.
    pub length: f64,
    /// `0..1` strength for the shader.
    pub strength: f64,
    /// Suggested number of shader taps.
    pub taps: u32,
}

/// One frame of resolved cursor overlay data.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorOverlaySample {
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_id: Option<ClipId>,
    pub visible: bool,
    pub opacity: f64,
    pub style: ezdit_model::CursorStyle,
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

impl Default for CursorOverlaySample {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            clip_id: None,
            visible: false,
            opacity: 0.0,
            style: ezdit_model::CursorStyle::Precise,
            shape: CursorShape::Arrow,
            size: 2.5,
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

/// A cursor shape change at one instant.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeSample {
    /// Source time in seconds.
    pub t: f64,
    /// Shape from this time on.
    pub shape: CursorShape,
}

/// A smoothed cursor path stored at a fixed rate.
///
/// Positions and velocities are stored as `f32`, matching the reference implementation, so the
/// sampled values are bit-for-bit stable across preview and export.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CursorPath {
    /// First stored second.
    pub start: f64,
    /// Stored frames per second.
    pub rate: f64,
    /// Captured surface width in pixels.
    pub width: u32,
    /// Captured surface height in pixels.
    pub height: u32,
    /// Last pointer event time, so sampling past the range can still fade the cursor.
    pub last_input: f64,
    /// Seconds without input before the cursor fades out.
    pub idle_hide: f64,
    /// Cursor shape changes sorted by time.
    pub shapes: Vec<ShapeSample>,
    /// Horizontal positions.
    pub x: Vec<f32>,
    /// Vertical positions.
    pub y: Vec<f32>,
    /// Horizontal spring velocity.
    pub vx: Vec<f32>,
    /// Vertical spring velocity.
    pub vy: Vec<f32>,
    /// `1` when the frame is visible, `0` otherwise.
    pub visible: Vec<u8>,
}

impl CursorPath {
    /// Number of stored frames.
    #[must_use]
    pub fn count(&self) -> usize {
        self.x.len()
    }

    /// Last stored second.
    #[must_use]
    pub fn end(&self) -> f64 {
        if self.count() == 0 {
            return self.start;
        }
        self.start + (self.count() - 1) as f64 / self.rate
    }
}

/// Sprite metrics for a semantic cursor shape.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorAppearance {
    /// Multiplier of the base sprite size.
    pub size: f64,
    /// Hotspot as a fraction of the sprite size.
    pub hotspot_x: f64,
    /// Hotspot as a fraction of the sprite size.
    pub hotspot_y: f64,
}

/// A mass–spring–damper configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringConfig {
    /// Spring stiffness.
    pub stiffness: f64,
    /// Damping coefficient.
    pub damping: f64,
    /// Mass.
    pub mass: f64,
}

/// Camera spring used by the zoom planner.
pub const CAMERA_SPRING: SpringConfig = SpringConfig {
    stiffness: 205.0,
    damping: 33.3,
    mass: 1.5,
};

/// Softer spring for a lazy camera pan.
pub const PAN_SPRING: SpringConfig = SpringConfig {
    stiffness: 130.0,
    damping: 26.0,
    mass: 1.0,
};

/// Critically damped spring used by reframing.
pub const REFRAME_SPRING: SpringConfig = SpringConfig {
    stiffness: 120.0,
    damping: 22.0,
    mass: 1.0,
};

/// Mutable state of one spring axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpringState {
    /// Current value.
    pub value: f64,
    /// Current velocity.
    pub velocity: f64,
}

/// Clamps a value to `[min, max]`.
#[must_use]
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

/// Clamps a value to `[0, 1]`.
#[must_use]
pub fn clamp01(value: f64) -> f64 {
    clamp(value, 0.0, 1.0)
}

/// Linear interpolation.
#[must_use]
pub fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

/// Hermite smoothstep on `0..1`.
#[must_use]
pub fn smoothstep(t: f64) -> f64 {
    let x = clamp01(t);
    x * x * (3.0 - 2.0 * x)
}

/// Smoothstep derivative, useful for speed ramps.
#[must_use]
pub fn smoothstep_slope(t: f64) -> f64 {
    let x = clamp01(t);
    6.0 * x * (1.0 - x)
}

/// Log-space interpolation, so `1.25 → 1.8` feels as even as `1 → 1.25`.
#[must_use]
pub fn log_lerp(from: f64, to: f64, t: f64) -> f64 {
    if from <= 0.0 || to <= 0.0 {
        return lerp(from, to, t);
    }
    (lerp(from.ln(), to.ln(), t)).exp()
}

/// Creates a spring at rest at `value`.
#[must_use]
pub fn spring_state(value: f64) -> SpringState {
    SpringState {
        value,
        velocity: 0.0,
    }
}

/// Advances a mass–spring–damper one frame, mutating `state`.
pub fn spring_step(state: &mut SpringState, target: f64, dt: f64, config: &SpringConfig) {
    if !dt.is_finite() || dt <= 0.0 || !target.is_finite() {
        return;
    }
    let stiffness = config.stiffness.max(0.0);
    let damping = config.damping.max(0.0);
    let mass = config.mass.max(1e-4);
    // Semi-implicit Euler stays stable below ~2/omega; 1/480 s keeps even stiff springs calm.
    let steps = clamp((dt * 480.0).ceil(), 1.0, 64.0) as u32;
    let h = dt / f64::from(steps);
    for _ in 0..steps {
        let acceleration = (stiffness * (target - state.value) - damping * state.velocity) / mass;
        state.velocity += acceleration * h;
        state.value += state.velocity * h;
    }
}

/// Closed-form critically damped response.
#[must_use]
pub fn critically_damped(target: f64, from: f64, omega: f64, t: f64) -> f64 {
    if t <= 0.0 {
        return from;
    }
    let x = omega * t;
    target - (target - from) * (1.0 + x) * (-x).exp()
}

/// Stable binary search: last index whose key is `<= value`, or `None`.
#[must_use]
pub fn last_index_at_or_before<K: Fn(usize) -> f64>(
    count: usize,
    value: f64,
    key: K,
) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let mut low: usize = 0;
    let mut high: usize = count - 1;
    let mut found: Option<usize> = None;
    loop {
        let middle = low + (high - low) / 2;
        if key(middle) <= value {
            found = Some(middle);
            low = middle + 1;
        } else {
            if middle == 0 {
                break;
            }
            high = middle - 1;
        }
        if low > high {
            break;
        }
    }
    found
}

/// Test-only telemetry and project builders shared by the crate's unit tests.
#[cfg(test)]
pub(crate) mod test_support {
    use ezdit_core::{
        ClipId, KeyModifiers, MouseButton, TelemetryEvent, TelemetrySource, TelemetryTrack, TrackId,
    };
    use ezdit_model::{Clip, ClipKind, Track};
    use serde_json::Value;
    use std::fs;

    /// Loads a golden fixture from `fixtures/golden/`.
    pub(crate) fn cases(name: &str) -> Vec<Value> {
        let path = format!(
            "{}/../../fixtures/golden/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(path).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Finds one named case in a golden fixture.
    pub(crate) fn case<'a>(fixture: &'a [Value], name: &str) -> &'a Value {
        fixture
            .iter()
            .find(|case| case.get("name").and_then(Value::as_str) == Some(name))
            .unwrap_or(&Value::Null)
    }

    /// Compares two JSON documents within `tolerance` absolute for all numbers.
    pub(crate) fn assert_close(actual: &Value, expected: &Value, path: &str, tolerance: f64) {
        match (actual, expected) {
            (Value::Number(left), Value::Number(right)) => {
                let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                    assert_eq!(actual, expected, "number changed at `{path}`");
                    return;
                };
                assert!(
                    (left - right).abs() <= tolerance,
                    "number changed at `{path}`: {left} != {right} (diff {})",
                    (left - right).abs()
                );
            }
            (Value::Array(left), Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "array length changed at `{path}`");
                for (index, (left, right)) in left.iter().zip(right).enumerate() {
                    assert_close(left, right, &format!("{path}[{index}]"), tolerance);
                }
            }
            (Value::Object(left), Value::Object(right)) => {
                let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
                keys.sort_unstable();
                keys.dedup();
                for key in keys {
                    let child = format!("{path}.{key}");
                    match (left.get(key), right.get(key)) {
                        (Some(left), Some(right)) => assert_close(left, right, &child, tolerance),
                        (None, None) => {}
                        _ => assert_eq!(
                            left.get(key),
                            right.get(key),
                            "field set changed at `{child}`"
                        ),
                    }
                }
            }
            _ => assert_eq!(actual, expected, "value changed at `{path}`"),
        }
    }

    /// Asserts that a value matches the fixture's expected output.
    pub(crate) fn assert_case(actual: &Value, expected: &Value, label: &str) {
        assert_close(actual, expected, label, 1e-6);
    }

    /// Wraps events in a 1920×1080 companion track, sorted by time.
    pub(crate) fn telemetry(mut events: Vec<TelemetryEvent>) -> TelemetryTrack {
        events.sort_by(|a, b| a.time().total_cmp(&b.time()));
        TelemetryTrack {
            version: 1,
            source: TelemetrySource::Companion,
            width: 1920,
            height: 1080,
            events,
            hud_rects: None,
        }
    }

    /// One pointer move.
    pub(crate) fn move_event(t: f64, x: f64, y: f64) -> TelemetryEvent {
        TelemetryEvent::Move { t, x, y }
    }

    /// A press/release pair 80 ms apart.
    pub(crate) fn click(t: f64, x: f64, y: f64) -> Vec<TelemetryEvent> {
        vec![
            TelemetryEvent::Down {
                t,
                x,
                y,
                button: MouseButton::Left,
            },
            TelemetryEvent::Up {
                t: t + 0.08,
                x,
                y,
                button: MouseButton::Left,
            },
        ]
    }

    /// A key press with no modifiers.
    #[allow(dead_code)]
    pub(crate) fn key_event(t: f64, key: &str, code: &str) -> TelemetryEvent {
        TelemetryEvent::Key {
            t,
            key: key.to_owned(),
            code: code.to_owned(),
            modifiers: KeyModifiers::default(),
            down: true,
        }
    }

    /// A linear left-to-right sweep, 61 evenly spaced samples.
    pub(crate) fn sweep(from_x: f64, to_x: f64, from: f64, to: f64) -> Vec<TelemetryEvent> {
        (0..=60)
            .map(|index| {
                let progress = f64::from(index) / 60.0;
                move_event(
                    from + (to - from) * progress,
                    from_x + (to_x - from_x) * progress,
                    0.5,
                )
            })
            .collect()
    }

    /// The reference `click(2)` track.
    pub(crate) fn click_track() -> TelemetryTrack {
        telemetry(click(2.0, 0.5, 0.5))
    }

    /// A screen clip with an explicit timeline window.
    pub(crate) fn clip_with_window(start: f64, source_in: f64, duration: f64) -> Clip {
        Clip {
            id: ClipId::from("clip-screen"),
            name: "clip-screen".to_owned(),
            kind: ClipKind::Screen,
            start,
            duration,
            source_in,
            media_id: None,
            transform: ezdit_model::Transform::default(),
            keyframes: ezdit_model::ClipKeyframes::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ezdit_model::ClipEffects::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: serde_json::Map::new(),
        }
    }

    /// A video track holding one screen clip.
    pub(crate) fn screen_track(clip: Clip) -> Track {
        Track {
            id: TrackId::from("track-screen"),
            kind: ezdit_model::TrackKind::Video,
            name: "track-screen".to_owned(),
            muted: false,
            locked: false,
            clips: vec![clip],
            extra: serde_json::Map::new(),
        }
    }
}
