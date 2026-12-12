//! Deterministic render math shared by the scene builder and the compositor.
//!
//! Everything here is pure and allocation-free so the preview loop can call it per frame. Time is
//! `f64` seconds; velocities are finite differences, never wall-clock based.

use ezdit_core::Viewport;
use ezdit_model::{ClipKeyframes, Easing, Keyframe};

use crate::Camera;

/// Smallest value used for log-space interpolation and scale clamps.
pub const EPSILON: f64 = 1e-6;

/// Clamps `value` into `min..=max`.
#[must_use]
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

/// Linear interpolation from `a` to `b`.
#[must_use]
pub fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Interpolates a positive quantity (zoom scale) in log space.
#[must_use]
pub fn log_lerp(a: f64, b: f64, t: f64) -> f64 {
    let safe_a = a.max(EPSILON);
    let safe_b = b.max(EPSILON);
    (lerp(safe_a.ln(), safe_b.ln(), t)).exp()
}

/// Hermite smoothstep between two edges.
#[must_use]
pub fn smoothstep(edge0: f64, edge1: f64, value: f64) -> f64 {
    if edge0 == edge1 {
        return if value < edge0 { 0.0 } else { 1.0 };
    }
    let t = clamp((value - edge0) / (edge1 - edge0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Smooth ease-in-out in `0..=1`.
#[must_use]
pub fn ease_in_out(t: f64) -> f64 {
    let clamped = clamp(t, 0.0, 1.0);
    clamped * clamped * (3.0 - 2.0 * clamped)
}

/// Applies a keyframe easing curve to a raw segment progress in `0..=1`.
#[must_use]
pub fn apply_easing(easing: Option<Easing>, t: f64) -> f64 {
    match easing {
        Some(Easing::EaseInOut) => ease_in_out(t),
        _ => clamp(t, 0.0, 1.0),
    }
}

/// How a keyframe segment interpolates its values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Interpolation {
    /// Straight linear interpolation.
    #[default]
    Linear,
    /// Log-space interpolation for positive quantities such as zoom scale.
    Log,
}

/// Samples a keyframe track, clamping outside the first/last keyframe.
///
/// Each segment uses the easing of its left keyframe, matching the TypeScript reference.
#[must_use]
pub fn evaluate_keyframes(
    keyframes: Option<&[Keyframe]>,
    time: f64,
    fallback: f64,
    interpolation: Interpolation,
) -> f64 {
    let Some(keyframes) = keyframes else {
        return fallback;
    };
    let Some(first) = keyframes.first() else {
        return fallback;
    };
    if time <= first.time {
        return first.value;
    }

    let mut previous = first;
    for current in &keyframes[1..] {
        if time <= current.time {
            let span = current.time - previous.time;
            let raw = if span <= EPSILON {
                1.0
            } else {
                (time - previous.time) / span
            };
            let t = apply_easing(previous.easing, raw);
            return match interpolation {
                Interpolation::Log => log_lerp(previous.value, current.value, t),
                Interpolation::Linear => lerp(previous.value, current.value, t),
            };
        }
        previous = current;
    }
    previous.value
}

/// Writes the camera state at `time` into `target`.
///
/// Scale interpolates in log space and the centre linearly. Velocity is a deterministic finite
/// difference from `previous_time` (normally one frame earlier).
pub fn write_camera(
    target: &mut Camera,
    keyframes: Option<&ClipKeyframes>,
    time: f64,
    width: f64,
    height: f64,
    previous_time: Option<f64>,
) {
    let scale = keyframes
        .and_then(|keys| keys.scale.as_deref())
        .map_or(1.0, |keys| {
            evaluate_keyframes(Some(keys), time, 1.0, Interpolation::Log).max(EPSILON)
        });
    let center_x = keyframes
        .and_then(|keys| keys.x.as_deref())
        .map_or(width * 0.5, |keys| {
            evaluate_keyframes(Some(keys), time, width * 0.5, Interpolation::Linear)
        });
    let center_y = keyframes
        .and_then(|keys| keys.y.as_deref())
        .map_or(height * 0.5, |keys| {
            evaluate_keyframes(Some(keys), time, height * 0.5, Interpolation::Linear)
        });

    target.scale = scale;
    target.center_x = center_x;
    target.center_y = center_y;
    target.velocity_x = 0.0;
    target.velocity_y = 0.0;
    target.velocity_scale = 0.0;
    // Keyframed cameras are flat: clear any zoom-effect channels a reused
    // camera struct may still hold from a previous frame.
    target.tilt_x = 0.0;
    target.tilt_y = 0.0;
    target.tilt_z = 0.0;
    target.perspective = 0.0;
    target.window_offset_x = 0.0;
    target.window_offset_y = 0.0;
    target.window_lift = 0.0;
    target.shadow_offset_x = 0.0;
    target.shadow_offset_y = 0.0;
    target.shadow_lift = 0.0;
    target.bg_offset_x = 0.0;
    target.bg_offset_y = 0.0;
    target.bg_scale = 1.0;
    target.bg_blur_boost = 0.0;
    target.lens_distortion = 0.0;
    target.lens_vignette = 0.0;

    if let Some(previous_time) = previous_time
        && previous_time < time
    {
        let dt = time - previous_time;
        let previous_scale = keyframes
            .and_then(|keys| keys.scale.as_deref())
            .map_or(1.0, |keys| {
                evaluate_keyframes(Some(keys), previous_time, 1.0, Interpolation::Log).max(EPSILON)
            });
        let previous_x = keyframes
            .and_then(|keys| keys.x.as_deref())
            .map_or(width * 0.5, |keys| {
                evaluate_keyframes(
                    Some(keys),
                    previous_time,
                    width * 0.5,
                    Interpolation::Linear,
                )
            });
        let previous_y =
            keyframes
                .and_then(|keys| keys.y.as_deref())
                .map_or(height * 0.5, |keys| {
                    evaluate_keyframes(
                        Some(keys),
                        previous_time,
                        height * 0.5,
                        Interpolation::Linear,
                    )
                });
        target.velocity_x = (center_x - previous_x) / dt;
        target.velocity_y = (center_y - previous_y) / dt;
        target.velocity_scale = (scale.ln() - previous_scale.ln()) / dt;
    }
}

/// One-off allocation-free convenience around [`write_camera`].
#[must_use]
pub fn camera_from_keyframes(
    keyframes: Option<&ClipKeyframes>,
    time: f64,
    width: f64,
    height: f64,
    previous_time: Option<f64>,
) -> Camera {
    let mut camera = Camera::centered(width, height);
    write_camera(&mut camera, keyframes, time, width, height, previous_time);
    camera
}

/// Clamps a normalized crop rectangle and returns `(x, y, width, height)`.
#[must_use]
pub fn clamp_crop(x: f64, y: f64, width: f64, height: f64) -> (f64, f64, f64, f64) {
    let x = x.clamp(0.0, 1.0);
    let y = y.clamp(0.0, 1.0);
    let width = width.clamp(0.0, 1.0 - x);
    let height = height.clamp(0.0, 1.0 - y);
    (x, y, width, height)
}

/// Returns `true` when a source time is covered by a clip.
#[must_use]
pub fn clip_is_visible(start: f64, duration: f64, time: f64) -> bool {
    time >= start && time < start + duration && duration > 0.0
}

/// Maps a project point through the camera into canvas pixels.
#[must_use]
pub fn project_to_screen(
    x: f64,
    y: f64,
    camera: &Camera,
    width: u32,
    height: u32,
    viewport: &Viewport,
) -> (f64, f64) {
    let half_width = f64::from(width) * 0.5;
    let half_height = f64::from(height) * 0.5;
    let scale = camera.scale.max(f64::EPSILON);
    let mapped_x = (x - camera.center_x) * scale + half_width;
    let mapped_y = (y - camera.center_y) * scale + half_height;
    let canvas_x = viewport.offset_x + mapped_x * viewport.scale;
    let canvas_y = viewport.offset_y + mapped_y * viewport.scale;
    (canvas_x, canvas_y)
}

/// Returns the inset applied by the background padding control, in project pixels.
#[must_use]
pub fn padding_inset(padding: f64, width: u32, height: u32) -> (f64, f64) {
    let padding = padding.clamp(0.0, 100.0) / 100.0 * 0.4;
    (f64::from(width) * padding, f64::from(height) * padding)
}

/// A directional motion-blur sample in normalized UV space.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MotionBlurSample {
    pub u: f64,
    pub v: f64,
    pub strength: f64,
}

/// Writes a motion-blur sample for a moving camera into `out`.
///
/// The gate keeps still frames perfectly sharp; `gain` lets a clip dial the effect down.
#[allow(clippy::too_many_arguments)]
pub fn write_motion_blur_sample(
    out: &mut MotionBlurSample,
    camera: &Camera,
    frame_seconds: f64,
    project_to_pixels_x: f64,
    project_to_pixels_y: f64,
    output_width: f64,
    output_height: f64,
    gain: f64,
) {
    let dx = -camera.velocity_x * camera.scale * frame_seconds * project_to_pixels_x;
    let dy = -camera.velocity_y * camera.scale * frame_seconds * project_to_pixels_y;
    let pixels = dx.hypot(dy);
    let threshold = 0.5;
    let strength = clamp((pixels - threshold) / 10.0, 0.0, 1.0) * clamp(gain, 0.0, 1.0);
    if strength <= 0.0 || pixels <= EPSILON {
        *out = MotionBlurSample::default();
        return;
    }
    let limit = 16.0 / pixels;
    let scale = limit.min(1.0) * strength;
    out.u = (dx / output_width.max(1.0)) * scale;
    out.v = (dy / output_height.max(1.0)) * scale;
    out.strength = strength;
}

/// Convenience wrapper around [`write_motion_blur_sample`] for callers outside the render loop.
#[must_use]
pub fn motion_blur_sample(
    camera: &Camera,
    frame_seconds: f64,
    project_to_pixels_x: f64,
    project_to_pixels_y: f64,
    output_width: f64,
    output_height: f64,
    gain: f64,
) -> MotionBlurSample {
    let mut out = MotionBlurSample::default();
    write_motion_blur_sample(
        &mut out,
        camera,
        frame_seconds,
        project_to_pixels_x,
        project_to_pixels_y,
        output_width,
        output_height,
        gain,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyframe(time: f64, value: f64) -> Keyframe {
        Keyframe {
            time,
            value,
            easing: None,
        }
    }

    #[test]
    fn primitives_match_the_reference() {
        assert_eq!(clamp(5.0, 0.0, 1.0), 1.0);
        assert_eq!(ease_in_out(0.5), 0.5);
        assert!((smoothstep(0.0, 1.0, 0.25) - 0.15625).abs() < 1e-12);
        assert!((log_lerp(1.0, 4.0, 0.5) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn keyframes_clamp_and_ease() {
        let track = [keyframe(0.0, 1.0), keyframe(1.0, 3.0), keyframe(2.0, 5.0)];
        assert_eq!(
            evaluate_keyframes(Some(&track), -1.0, 0.0, Interpolation::Linear),
            1.0
        );
        assert_eq!(
            evaluate_keyframes(Some(&track), 9.0, 0.0, Interpolation::Linear),
            5.0
        );
        assert_eq!(
            evaluate_keyframes(Some(&track), 0.5, 0.0, Interpolation::Linear),
            2.0
        );
    }

    #[test]
    fn camera_velocity_is_a_finite_difference() {
        let keys = ClipKeyframes {
            scale: Some(vec![keyframe(0.0, 1.0), keyframe(1.0, 2.0)]),
            x: Some(vec![keyframe(0.0, 0.0), keyframe(1.0, 100.0)]),
            y: Some(vec![keyframe(0.0, 100.0), keyframe(1.0, 200.0)]),
        };
        let camera = camera_from_keyframes(Some(&keys), 0.5, 1920.0, 1080.0, Some(0.25));
        assert!((camera.scale - std::f64::consts::SQRT_2).abs() < 1e-12);
        assert!((camera.center_x - 50.0).abs() < 1e-12);
        assert!((camera.center_y - 150.0).abs() < 1e-12);
        assert!((camera.velocity_x - 100.0).abs() < 1e-12);
        assert!((camera.velocity_scale - std::f64::consts::LN_2).abs() < 1e-12);
    }
}
