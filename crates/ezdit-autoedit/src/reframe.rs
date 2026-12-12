//! Reframing: derive a smooth crop path for vertical (9:16) or square (1:1) exports.
//!
//! The crop follows the cursor, and while a zoom is active it follows the zoom camera instead so
//! the subject stays put. Safe margins keep the pointer away from the crop edge; a dead-zone plus
//! a spring makes the motion calm rather than twitchy.
//!
//! The cursor comes from [`crate::build_cursor_path`], so reframe and the cursor overlay share one
//! smoothed path and never drift.

use ezdit_core::TelemetryTrack;

use crate::{Bounds, CameraKeyframe, CameraPose, CursorOptions, CursorSample, ReframeKeyframe};

/// Stiffness of the crop spring; lower than the cursor spring so the frame glides.
pub const REFRAME_STIFFNESS: f64 = 120.0;
/// Damping of the crop spring.
pub const REFRAME_DAMPING: f64 = 22.0;
/// Mass of the crop spring.
pub const REFRAME_MASS: f64 = 1.0;

/// Tuning for [`plan_reframe`].
#[derive(Clone, Debug, PartialEq)]
pub struct ReframeOptions {
    /// Target aspect ratio, width / height. Default `9 / 16`.
    pub target_aspect: f64,
    /// Keyframes per second.
    pub sample_rate: f64,
    /// Fraction of the crop kept clear around the subject.
    pub safe: f64,
    /// Fraction of the crop the subject may roam before the crop pans.
    pub dead_zone: f64,
    /// Spring stiffness.
    pub stiffness: f64,
    /// Spring damping.
    pub damping: f64,
    /// Spring mass.
    pub mass: f64,
    /// Optional zoom camera; used as the focus while zoomed.
    pub camera: Option<Vec<CameraKeyframe>>,
    /// Explicit recording duration, seconds.
    pub end_time: Option<f64>,
}

impl Default for ReframeOptions {
    fn default() -> Self {
        Self {
            target_aspect: 9.0 / 16.0,
            sample_rate: 60.0,
            safe: 0.06,
            dead_zone: 0.6,
            stiffness: REFRAME_STIFFNESS,
            damping: REFRAME_DAMPING,
            mass: REFRAME_MASS,
            camera: None,
            end_time: None,
        }
    }
}

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

fn clamp01(value: f64) -> f64 {
    clamp(value, 0.0, 1.0)
}

fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}

fn log_lerp(from: f64, to: f64, t: f64) -> f64 {
    if from <= 0.0 || to <= 0.0 {
        lerp(from, to, t)
    } else {
        (lerp(from.ln(), to.ln(), t)).exp()
    }
}

fn last_index_at_or_before<Item>(
    items: &[Item],
    value: f64,
    key: impl Fn(&Item) -> f64,
) -> Option<usize> {
    let mut low = 0_usize;
    let mut high = items.len().checked_sub(1)?;
    let mut found = None;
    loop {
        let middle = (low + high) / 2;
        if key(&items[middle]) <= value {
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

struct SpringState {
    value: f64,
    velocity: f64,
}

fn spring_step(
    state: &mut SpringState,
    target: f64,
    dt: f64,
    stiffness: f64,
    damping: f64,
    mass: f64,
) {
    if !dt.is_finite() || dt <= 0.0 || !target.is_finite() {
        return;
    }
    let stiffness = stiffness.max(0.0);
    let damping = damping.max(0.0);
    let mass = mass.max(1e-4);
    let steps = ((dt * 480.0).ceil() as u32).clamp(1, 64);
    let h = dt / f64::from(steps);
    for _ in 0..steps {
        let acceleration = (stiffness * (target - state.value) - damping * state.velocity) / mass;
        state.velocity += acceleration * h;
        state.value += state.velocity * h;
    }
}

fn sample_camera(keyframes: &[CameraKeyframe], t: f64, pose: &mut CameraPose) {
    let Some(first) = keyframes.first() else {
        *pose = CameraPose::default();
        return;
    };
    let last = keyframes.last().unwrap_or(first);
    if t <= first.t {
        pose.scale = first.scale;
        pose.cx = first.cx;
        pose.cy = first.cy;
        return;
    }
    if t >= last.t {
        pose.scale = last.scale;
        pose.cx = last.cx;
        pose.cy = last.cy;
        return;
    }
    let index = last_index_at_or_before(keyframes, t, |frame| frame.t).unwrap_or(0);
    let before = &keyframes[index];
    let after = &keyframes[(index + 1).min(keyframes.len() - 1)];
    let span = after.t - before.t;
    let alpha = if span > 0.0 {
        clamp01((t - before.t) / span)
    } else {
        0.0
    };
    pose.scale = log_lerp(before.scale, after.scale, alpha);
    pose.cx = lerp(before.cx, after.cx, alpha);
    pose.cy = lerp(before.cy, after.cy, alpha);
}

/// Crop size for a target aspect, in normalized source coordinates.
#[must_use]
pub fn reframe_size(source_width: f64, source_height: f64, target_aspect: f64) -> (f64, f64) {
    let width = if source_width > 0.0 {
        source_width
    } else {
        1920.0
    };
    let height = if source_height > 0.0 {
        source_height
    } else {
        1080.0
    };
    let source_aspect = width / height;
    let target = if target_aspect.is_finite() {
        target_aspect.max(0.01)
    } else {
        9.0 / 16.0
    };
    if source_aspect >= target {
        (target / source_aspect, 1.0)
    } else {
        (1.0, source_aspect / target)
    }
}

fn safe_range(size: f64, safe: f64) -> (f64, f64) {
    let hard_min = size / 2.0;
    let hard_max = 1.0 - size / 2.0;
    let inset = safe * size;
    let min = hard_min + inset;
    let max = hard_max - inset;
    if min <= max {
        (min, max)
    } else {
        (hard_min, hard_max)
    }
}

/// Builds the crop path. Returns one keyframe per sample from `0` to the recording duration.
#[must_use]
pub fn plan_reframe(track: &TelemetryTrack, options: &ReframeOptions) -> Vec<ReframeKeyframe> {
    let duration = crate::track_duration(track, options.end_time);
    if duration <= 0.0 {
        return Vec::new();
    }
    let rate = clamp(options.sample_rate, 10.0, 240.0);
    let count = ((duration * rate).floor() as usize + 1).max(2);
    let dt = 1.0 / rate;
    let (w, h) = reframe_size(
        f64::from(track.width),
        f64::from(track.height),
        options.target_aspect,
    );
    let (safe_x_min, safe_x_max) = safe_range(w, clamp01(options.safe));
    let (safe_y_min, safe_y_max) = safe_range(h, clamp01(options.safe));
    let dead_x = options.dead_zone.max(0.0) * w * 0.5;
    let dead_y = options.dead_zone.max(0.0) * h * 0.5;

    let path = crate::build_cursor_path(track, &CursorOptions::default());
    let mut cursor = CursorSample {
        x: 0.0,
        y: 0.0,
        vx: 0.0,
        vy: 0.0,
        speed: 0.0,
        visible: false,
        shape: ezdit_core::CursorShape::Arrow,
    };
    let mut zoom = CameraPose::default();

    let mut centre_x = SpringState {
        value: 0.5,
        velocity: 0.0,
    };
    let mut centre_y = SpringState {
        value: 0.5,
        velocity: 0.0,
    };
    let mut target_x = 0.5_f64;
    let mut target_y = 0.5_f64;
    let mut frames = Vec::with_capacity(count);

    for frame in 0..count {
        let t = frame as f64 * dt;
        let mut focus_x = target_x;
        let mut focus_y = target_y;
        crate::sample_cursor(&path, t, &mut cursor);
        if cursor.visible {
            focus_x = cursor.x;
            focus_y = cursor.y;
        }
        if let Some(camera) = options.camera.as_deref() {
            sample_camera(camera, t, &mut zoom);
            if zoom.scale > 1.02 {
                focus_x = zoom.cx;
                focus_y = zoom.cy;
            }
        }

        if focus_x > target_x + dead_x {
            target_x = focus_x - dead_x;
        } else if focus_x < target_x - dead_x {
            target_x = focus_x + dead_x;
        }
        if focus_y > target_y + dead_y {
            target_y = focus_y - dead_y;
        } else if focus_y < target_y - dead_y {
            target_y = focus_y + dead_y;
        }
        target_x = clamp(target_x, safe_x_min, safe_x_max);
        target_y = clamp(target_y, safe_y_min, safe_y_max);

        spring_step(
            &mut centre_x,
            target_x,
            dt,
            options.stiffness,
            options.damping,
            options.mass,
        );
        spring_step(
            &mut centre_y,
            target_y,
            dt,
            options.stiffness,
            options.damping,
            options.mass,
        );

        frames.push(ReframeKeyframe {
            t,
            cx: clamp(centre_x.value, w / 2.0, 1.0 - w / 2.0),
            cy: clamp(centre_y.value, h / 2.0, 1.0 - h / 2.0),
            w,
            h,
        });
    }

    frames
}

/// Samples a crop path at any time.
#[must_use]
pub fn sample_reframe(keyframes: &[ReframeKeyframe], t: f64) -> ReframeKeyframe {
    let Some(first) = keyframes.first() else {
        return ReframeKeyframe {
            t,
            cx: 0.5,
            cy: 0.5,
            w: 1.0,
            h: 1.0,
        };
    };
    let last = keyframes.last().unwrap_or(first);
    if t <= first.t {
        return ReframeKeyframe { t, ..*first };
    }
    if t >= last.t {
        return ReframeKeyframe { t, ..*last };
    }
    let index = last_index_at_or_before(keyframes, t, |frame| frame.t).unwrap_or(0);
    let before = &keyframes[index];
    let after = &keyframes[(index + 1).min(keyframes.len() - 1)];
    let span = after.t - before.t;
    let alpha = if span > 0.0 {
        clamp01((t - before.t) / span)
    } else {
        0.0
    };
    ReframeKeyframe {
        t,
        cx: lerp(before.cx, after.cx, alpha),
        cy: lerp(before.cy, after.cy, alpha),
        w: lerp(before.w, after.w, alpha),
        h: lerp(before.h, after.h, alpha),
    }
}

/// Aspect-fits a `source_width` × `source_height` rect inside a canvas and
/// centres it: the largest rect with the source's aspect ratio that fits
/// entirely within `canvas_width` × `canvas_height`.
///
/// This is the clean "contain" fit used when the canvas aspect changes: a
/// 1920×1080 screen recording centred in a 1080×1920 canvas becomes
/// 1080×607.5 at `(0, 656.25)` — fully visible, undistorted.
#[must_use]
pub fn fit_bounds_inside(
    Bounds {
        w: source_width,
        h: source_height,
        ..
    }: Bounds,
    canvas_width: f64,
    canvas_height: f64,
) -> Bounds {
    let canvas_width = if canvas_width.is_finite() && canvas_width > 0.0 {
        canvas_width
    } else {
        1920.0
    };
    let canvas_height = if canvas_height.is_finite() && canvas_height > 0.0 {
        canvas_height
    } else {
        1080.0
    };
    let width = if source_width.is_finite() && source_width > 0.0 {
        source_width
    } else {
        canvas_width
    };
    let height = if source_height.is_finite() && source_height > 0.0 {
        source_height
    } else {
        canvas_height
    };
    let scale = (canvas_width / width).min(canvas_height / height);
    let fitted_width = width * scale;
    let fitted_height = height * scale;
    Bounds {
        x: (canvas_width - fitted_width) / 2.0,
        y: (canvas_height - fitted_height) / 2.0,
        w: fitted_width,
        h: fitted_height,
    }
}

/// Reframes one placed clip rect for a new canvas size.
///
/// `current` is the clip's rect in the *old* canvas (`old_width` ×
/// `old_height`, project pixels). The result always lies entirely inside the
/// new canvas and preserves the clip's aspect ratio:
///
/// - Primary layers (`picture_in_picture == false`, e.g. the screen take)
///   are aspect-fitted and centred via [`fit_bounds_inside`], so switching
///   16:9 → 9:16 proportions the whole picture instead of spilling over the
///   new edges.
/// - Picture-in-picture layers (e.g. the webcam bubble) keep their relative
///   position: their size scales by the uniform canvas scale
///   `min(new/old)` so they stay proportionally the same on screen, and
///   their right/bottom edges keep the same normalized position in the new
///   canvas (a bottom-right bubble stays bottom-right), clamped inside.
#[must_use]
pub fn reframe_bounds_for_canvas(
    current: Bounds,
    old_width: f64,
    old_height: f64,
    new_width: f64,
    new_height: f64,
    picture_in_picture: bool,
) -> Bounds {
    let old_width = if old_width.is_finite() && old_width > 0.0 {
        old_width
    } else {
        new_width
    };
    let old_height = if old_height.is_finite() && old_height > 0.0 {
        old_height
    } else {
        new_height
    };
    let new_width = if new_width.is_finite() && new_width > 0.0 {
        new_width
    } else {
        old_width
    };
    let new_height = if new_height.is_finite() && new_height > 0.0 {
        new_height
    } else {
        old_height
    };
    if !picture_in_picture {
        return fit_bounds_inside(current, new_width, new_height);
    }
    let uniform_scale = (new_width / old_width).min(new_height / old_height);
    let mut width = if current.w.is_finite() && current.w > 0.0 {
        current.w * uniform_scale
    } else {
        new_width
    };
    let mut height = if current.h.is_finite() && current.h > 0.0 {
        current.h * uniform_scale
    } else {
        new_height
    };
    // A bubble that would still overflow the new canvas is contain-fitted.
    let overflow = (new_width / width).min(new_height / height);
    if overflow < 1.0 {
        width *= overflow;
        height *= overflow;
    }
    // Keep the same normalized right/bottom edges, then clamp inside.
    let right = if current.x.is_finite() && current.w.is_finite() {
        (current.x + current.w) / old_width
    } else {
        1.0
    };
    let bottom = if current.y.is_finite() && current.h.is_finite() {
        (current.y + current.h) / old_height
    } else {
        1.0
    };
    let x = (right * new_width - width).clamp(0.0, (new_width - width).max(0.0));
    let y = (bottom * new_height - height).clamp(0.0, (new_height - height).max(0.0));
    Bounds {
        x,
        y,
        w: width,
        h: height,
    }
}

/// Crop rectangle in normalized source coordinates, ready for the compositor.
#[must_use]
pub fn reframe_rect(keyframe: &ReframeKeyframe) -> Bounds {
    Bounds {
        x: keyframe.cx - keyframe.w / 2.0,
        y: keyframe.cy - keyframe.h / 2.0,
        w: keyframe.w,
        h: keyframe.h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::{TelemetryEvent, TelemetrySource};
    use serde_json::Value;
    use std::fs;

    fn fixture() -> Vec<Value> {
        let path = format!(
            "{}/../../fixtures/golden/autoedit-reframe.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = fs::read_to_string(path).expect("fixture is readable");
        serde_json::from_str(&text).expect("fixture parses")
    }

    fn assert_json_close(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Number(left), Value::Number(right)) => {
                let (Some(left), Some(right)) = (left.as_f64(), right.as_f64()) else {
                    assert_eq!(actual, expected, "number changed at `{path}`");
                    return;
                };
                assert!(
                    (left - right).abs() <= 1e-6,
                    "number changed at `{path}`: {left} != {right}"
                );
            }
            (Value::Array(left), Value::Array(right)) => {
                assert_eq!(left.len(), right.len(), "array length changed at `{path}`");
                for (index, (left, right)) in left.iter().zip(right).enumerate() {
                    assert_json_close(left, right, &format!("{path}[{index}]"));
                }
            }
            (Value::Object(left), Value::Object(right)) => {
                let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
                keys.sort();
                keys.dedup();
                for key in keys {
                    let left = left.get(key).unwrap_or(&Value::Null);
                    let right = right.get(key).unwrap_or(&Value::Null);
                    assert_json_close(left, right, &format!("{path}.{key}"));
                }
            }
            _ => assert_eq!(actual, expected, "value changed at `{path}`"),
        }
    }

    fn sweep_track() -> TelemetryTrack {
        let events: Vec<TelemetryEvent> = (0..=60)
            .map(|index| {
                let progress = f64::from(index) / 60.0;
                TelemetryEvent::Move {
                    t: 3.0 * progress,
                    x: 0.1 + 0.8 * progress,
                    y: 0.5,
                }
            })
            .collect();
        TelemetryTrack {
            version: 1,
            source: TelemetrySource::Companion,
            width: 1920,
            height: 1080,
            events,
            hud_rects: None,
        }
    }

    fn keyframe_json(frame: &ReframeKeyframe) -> Value {
        serde_json::to_value(frame).expect("serialises")
    }

    #[test]
    fn golden_size_and_primitives() {
        let cases = fixture();
        let size_case = cases
            .iter()
            .find(|case| case["name"] == "size")
            .expect("size case");
        let expected = &size_case["output"];
        let (w, h) = reframe_size(1920.0, 1080.0, 9.0 / 16.0);
        assert_json_close(
            &serde_json::json!({ "w": w, "h": h }),
            &expected["nineBySixteen"],
            "nineBySixteen",
        );
        let (w, h) = reframe_size(1920.0, 1080.0, 1.0);
        assert_json_close(
            &serde_json::json!({ "w": w, "h": h }),
            &expected["square"],
            "square",
        );
        let (w, h) = reframe_size(1000.0, 1000.0, 9.0 / 16.0);
        assert_json_close(
            &serde_json::json!({ "w": w, "h": h }),
            &expected["small"],
            "small",
        );
    }

    #[test]
    fn canvas_change_reframes_primary_and_pip_inside_new_bounds() {
        // 1920×1080 → 1080×1920: the fullscreen screen take contain-fits,
        // centred, aspect preserved.
        let screen = reframe_bounds_for_canvas(
            Bounds {
                x: 0.0,
                y: 0.0,
                w: 1920.0,
                h: 1080.0,
            },
            1920.0,
            1080.0,
            1080.0,
            1920.0,
            false,
        );
        assert_eq!(screen.w, 1080.0);
        assert_eq!(screen.h, 607.5);
        assert_eq!(screen.x, 0.0);
        assert_eq!(screen.y, 656.25);

        // The 360×360 bottom-right webcam bubble scales by the uniform
        // canvas scale (1080 / 1920) and keeps its bottom-right corner.
        let webcam = reframe_bounds_for_canvas(
            Bounds {
                x: 1512.0,
                y: 672.0,
                w: 360.0,
                h: 360.0,
            },
            1920.0,
            1080.0,
            1080.0,
            1920.0,
            true,
        );
        assert_eq!(webcam.w, 202.5);
        assert_eq!(webcam.h, 202.5);
        assert!(webcam.x >= 0.0 && webcam.y >= 0.0);
        assert!(webcam.x + webcam.w <= 1080.0);
        assert!(webcam.y + webcam.h <= 1920.0);
        assert!(webcam.x > 540.0 && webcam.y > 960.0, "stays bottom-right");

        // Invalid inputs fall back to a full-canvas primary fit.
        let fallback = fit_bounds_inside(
            Bounds {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: -1.0,
            },
            1080.0,
            1920.0,
        );
        assert_eq!((fallback.w, fallback.h), (1080.0, 1920.0));
    }

    #[test]
    fn sample_and_empty_are_safe() {
        let empty = plan_reframe(
            &TelemetryTrack {
                version: 1,
                source: TelemetrySource::Companion,
                width: 1920,
                height: 1080,
                events: Vec::new(),
                hud_rects: None,
            },
            &ReframeOptions::default(),
        );
        assert!(empty.is_empty());
        let sampled = sample_reframe(&empty, 1.0);
        assert_eq!(sampled.cx, 0.5);
        assert_eq!(sampled.w, 1.0);

        let frames = [
            ReframeKeyframe {
                t: 0.0,
                cx: 0.25,
                cy: 0.5,
                w: 0.5,
                h: 1.0,
            },
            ReframeKeyframe {
                t: 1.0,
                cx: 0.75,
                cy: 0.5,
                w: 0.5,
                h: 1.0,
            },
        ];
        assert_json_close(
            &serde_json::to_value(sample_reframe(&frames, 0.25)).expect("serialises"),
            &serde_json::json!({ "t": 0.25, "cx": 0.375, "cy": 0.5, "w": 0.5, "h": 1.0 }),
            "sample",
        );
        let rect = reframe_rect(&frames[0]);
        assert_json_close(
            &serde_json::to_value(rect).expect("serialises"),
            &serde_json::json!({ "x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0 }),
            "rect",
        );
    }

    #[test]
    fn golden_plan() {
        let cases = fixture();
        let case = cases
            .iter()
            .find(|case| case["name"] == "plan")
            .expect("plan case");
        let expected = &case["output"];
        let frames = plan_reframe(
            &sweep_track(),
            &ReframeOptions {
                end_time: Some(3.0),
                ..ReframeOptions::default()
            },
        );
        assert_json_close(
            &serde_json::json!(frames.len()),
            &expected["count"],
            "count",
        );
        let first: Vec<Value> = frames.iter().take(3).map(keyframe_json).collect();
        assert_json_close(&Value::Array(first), &expected["first"], "first");
        let middle_start = frames.len() / 2;
        let middle: Vec<Value> = frames
            .iter()
            .skip(middle_start)
            .take(3)
            .map(keyframe_json)
            .collect();
        assert_json_close(&Value::Array(middle), &expected["middle"], "middle");
        let last: Vec<Value> = frames
            .iter()
            .rev()
            .take(3)
            .rev()
            .map(keyframe_json)
            .collect();
        assert_json_close(&Value::Array(last), &expected["last"], "last");
        let sampled: Vec<Value> = [0.0, 1.0, 2.0, 3.0]
            .iter()
            .map(|t| keyframe_json(&sample_reframe(&frames, *t)))
            .collect();
        assert_json_close(&Value::Array(sampled), &expected["sampled"], "sampled");
        assert_json_close(
            &serde_json::to_value(reframe_rect(&frames[0])).expect("serialises"),
            &expected["rect"],
            "rect",
        );
        let square: Vec<Value> = plan_reframe(
            &sweep_track(),
            &ReframeOptions {
                end_time: Some(3.0),
                target_aspect: 1.0,
                ..ReframeOptions::default()
            },
        )
        .iter()
        .take(2)
        .map(keyframe_json)
        .collect();
        assert_json_close(&Value::Array(square), &expected["square"], "square");
    }
}
