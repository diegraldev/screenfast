//! Camera sampling for auto-zoom plans.
//!
//! [`camera_at`] turns a plan's (possibly user-edited) segments into the camera for one instant,
//! so preview, export, thumbnails and scrubbing agree. The function writes into a caller-provided
//! [`CameraState`] and never allocates, which keeps it safe inside the render loop.

use ezdit_core::TelemetryTrack;
use ezdit_model::{ZoomEase, ZoomSegment};

use crate::cursor;
use crate::types::{
    CameraKeyframe, CameraState, ZoomPlan, clamp, clamp01, last_index_at_or_before, lerp, log_lerp,
    smoothstep,
};

/// Last telemetry timestamp, or an explicit recording duration.
#[must_use]
pub fn track_duration(track: &TelemetryTrack, end_time: Option<f64>) -> f64 {
    if let Some(end) = end_time
        && end.is_finite()
    {
        return end.max(0.0);
    }
    track
        .events
        .iter()
        .map(ezdit_core::TelemetryEvent::time)
        .filter(|t| t.is_finite())
        .fold(0.0, f64::max)
}

fn ease_weight(progress: f64, ease: ZoomEase) -> f64 {
    let x = clamp01(progress);
    match ease {
        ZoomEase::Linear => x,
        ZoomEase::EaseInOut => smoothstep(x),
        ZoomEase::Spring => {
            // Normalized critically damped step: 1 − (1 + 7x)e^(−7x), exactly 0→1.
            let value = 1.0 - (1.0 + 7.0 * x) * (-7.0 * x).exp();
            let end = 1.0 - 8.0 * (-7.0_f64).exp();
            clamp01(value / end)
        }
    }
}

fn active_segment_at(segments: &[ZoomSegment], t: f64) -> Option<&ZoomSegment> {
    let mut active: Option<&ZoomSegment> = None;
    for segment in segments {
        if !segment.start.is_finite() || !segment.end.is_finite() {
            continue;
        }
        if t < segment.start || t >= segment.end {
            continue;
        }
        let scale = if segment.scale.is_finite() {
            segment.scale.max(1.0)
        } else {
            1.0
        };
        if scale <= 1.0001 {
            continue;
        }
        if active.is_none_or(|current| scale > current.scale.max(1.0)) {
            active = Some(segment);
        }
    }
    active
}

/// Samples the camera at a source time from the plan, writing into `out`.
///
/// Segments with `focus.mode: auto` follow the plan's smoothed cursor; `fixed` stays on the
/// authored point. `spotlight.intensity` follows the same envelope as the zoom. `out` is fully
/// overwritten on every call and no memory is allocated.
pub fn camera_at(plan: &ZoomPlan, time: f64, out: &mut CameraState) {
    *out = CameraState {
        scale: 1.0,
        cx: 0.5,
        cy: 0.5,
        velocity: 0.0,
        spotlight: crate::types::CameraSpotlightState::default(),
        effect: ezdit_model::ZoomEffect::Classic,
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
    };
    if !time.is_finite() {
        return;
    }
    let Some(segment) = active_segment_at(&plan.segments, time) else {
        return;
    };

    let start = segment.start.min(segment.end).max(0.0);
    let end = start.max(segment.end);
    let span = end - start;
    let target_scale = clamp(
        if segment.scale.is_finite() {
            segment.scale
        } else {
            1.0
        },
        1.0,
        8.0,
    );
    if span <= 0.0 || target_scale <= 1.0001 {
        return;
    }

    let ramp_in = clamp(
        segment
            .ramp_in
            .unwrap_or_else(|| (0.6 + 0.55 * target_scale.ln()).min(span * 0.45)),
        0.0,
        span,
    );
    let ramp_out = clamp(
        segment.ramp_out.unwrap_or_else(|| 1.0_f64.min(span * 0.45)),
        0.0,
        span,
    );
    let in_progress = if ramp_in > 0.0 {
        clamp01((time - start) / ramp_in)
    } else {
        1.0
    };
    let out_progress = if ramp_out > 0.0 {
        clamp01((end - time) / ramp_out)
    } else {
        1.0
    };
    let weight = ease_weight(
        in_progress.min(out_progress),
        segment.ease.unwrap_or(ZoomEase::Spring),
    );
    let scale = log_lerp(1.0, target_scale, weight);

    let anchor_x = if segment.focus.x.is_finite() {
        segment.focus.x
    } else {
        0.5
    };
    let anchor_y = if segment.focus.y.is_finite() {
        segment.focus.y
    } else {
        0.5
    };
    let mut cx = anchor_x;
    let mut cy = anchor_y;
    let mut velocity = 0.0;
    if segment.focus.mode == ezdit_model::ZoomFocusMode::Auto && plan.cursor.count() > 0 {
        let path = &plan.cursor;
        if time >= path.start {
            let mut cursor_sample = crate::types::CursorSample::default();
            cursor::sample_cursor(path, time, &mut cursor_sample);
            // Hold the click anchor through the ramp so the focus lands on the click, then follow
            // the smoothed pointer. Without this the spring lag chases a stale position.
            let settle = (ramp_in * 0.5).max(0.25);
            let follow = smoothstep((time - (start + ramp_in)) / settle);
            cx = lerp(anchor_x, cursor_sample.x, follow);
            cy = lerp(anchor_y, cursor_sample.y, follow);
            velocity = (cursor_sample.vx.hypot(cursor_sample.vy)) * follow;
        }
    }

    let half = 0.5_f64.min(0.5 / scale.max(1.0));
    out.scale = scale;
    out.cx = clamp(cx, half, 1.0 - half);
    out.cy = clamp(cy, half, 1.0 - half);
    out.velocity = velocity;

    // 3D tilt follows the same eased envelope as the zoom itself, so it eases back to
    // exactly flat at 1×. The focus offset leans the plane toward/away from the click.
    let effect = segment.resolved_effect(plan.default_effect);
    let tilt = effect.tilt(weight, out.cx, out.cy, time);
    out.effect = effect;
    out.weight = weight;
    out.tilt_x = tilt.pitch;
    out.tilt_y = tilt.yaw;
    out.perspective = tilt.perspective;
    out.tilt_z = tilt.roll;
    out.window_offset_x = tilt.window_offset_x;
    out.window_offset_y = tilt.window_offset_y;
    out.window_lift = tilt.window_lift;
    out.shadow_offset_x = tilt.shadow_offset_x;
    out.shadow_offset_y = tilt.shadow_offset_y;
    out.shadow_lift = tilt.shadow_lift;
    out.bg_offset_x = tilt.bg_offset_x;
    out.bg_offset_y = tilt.bg_offset_y;
    out.bg_scale = tilt.bg_scale;
    out.bg_blur_boost = tilt.bg_blur_boost;
    out.lens_distortion = tilt.lens_distortion;
    out.lens_vignette = tilt.lens_vignette;

    if let Some(spotlight) = segment.spotlight.as_ref()
        && spotlight.enabled
    {
        out.spotlight.intensity = clamp01(spotlight.dim) * weight;
        out.spotlight.radius = clamp(spotlight.radius, 0.0, 1.0);
        out.spotlight.feather = clamp01(spotlight.feather);
    }
}

/// Samples a precomputed camera track at any time.
///
/// Scale is interpolated in log space and the focus linearly, matching the authored motion. The
/// result is written into `out` when provided, otherwise returned by value.
#[must_use]
pub fn sample_camera_at(keyframes: &[CameraKeyframe], time: f64) -> crate::types::CameraPose {
    let mut out = crate::types::CameraPose::default();
    sample_camera_into(keyframes, time, &mut out);
    out
}

/// Allocation-free variant of [`sample_camera_at`].
pub fn sample_camera_into(
    keyframes: &[CameraKeyframe],
    time: f64,
    out: &mut crate::types::CameraPose,
) {
    *out = crate::types::CameraPose::default();
    let Some(first) = keyframes.first() else {
        return;
    };
    let Some(last) = keyframes.last() else {
        return;
    };
    if time <= first.t {
        out.scale = first.scale;
        out.cx = first.cx;
        out.cy = first.cy;
        return;
    }
    if time >= last.t {
        out.scale = last.scale;
        out.cx = last.cx;
        out.cy = last.cy;
        return;
    }
    let index = last_index_at_or_before(keyframes.len(), time, |slot| keyframes[slot].t);
    let before = index.map_or(first, |slot| &keyframes[slot]);
    let after = index.map_or(first, |slot| {
        &keyframes[(slot + 1).min(keyframes.len() - 1)]
    });
    let span = after.t - before.t;
    let alpha = if span > 0.0 {
        clamp01((time - before.t) / span)
    } else {
        0.0
    };
    out.scale = log_lerp(before.scale, after.scale, alpha);
    out.cx = lerp(before.cx, after.cx, alpha);
    out.cy = lerp(before.cy, after.cy, alpha);
}

/// Samples the camera into keyframes for renderers that prefer a precomputed track.
#[must_use]
pub fn build_camera_keyframes(
    track: &TelemetryTrack,
    segments: &[ZoomSegment],
    options: &crate::AutoZoomOptions,
    cursor_path: &crate::types::CursorPath,
) -> Vec<CameraKeyframe> {
    if segments.is_empty() {
        return Vec::new();
    }
    let mut first_start = f64::INFINITY;
    let mut last_end = f64::NEG_INFINITY;
    for segment in segments {
        if !segment.start.is_finite() || !segment.end.is_finite() {
            continue;
        }
        first_start = first_start.min(segment.start);
        last_end = last_end.max(segment.end);
    }
    if !first_start.is_finite() || !last_end.is_finite() {
        return Vec::new();
    }

    let rate = clamp(options.sample_rate, 24.0, 480.0);
    let pre_roll = options.pre_roll.max(0.0);
    let post_roll = options.post_roll.max(0.0);
    let duration = track_duration(track, options.end_time).max(last_end + post_roll);
    let from = (first_start - pre_roll).max(0.0);
    let to = duration.min((last_end + post_roll).max(from + 1.0 / rate));
    let count = (f64::floor((to - from) * rate) as usize + 1).max(2);
    let dt = 1.0 / rate;

    let plan = ZoomPlan {
        default_effect: ezdit_model::ZoomEffect::Classic,
        segments: segments.to_vec(),
        keyframes: Vec::new(),
        duration,
        cursor: cursor_path.clone(),
    };
    let mut camera = CameraState::default();
    let mut frames = Vec::with_capacity(count);
    for frame in 0..count {
        let t = from + frame as f64 * dt;
        camera_at(&plan, t, &mut camera);
        frames.push(CameraKeyframe {
            t,
            scale: camera.scale,
            cx: camera.cx,
            cy: camera.cy,
        });
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::test_support::click_track;

    #[test]
    fn identity_when_no_segment() {
        let plan = ZoomPlan::default();
        let mut state = CameraState::default();
        camera_at(&plan, 1.0, &mut state);
        assert_eq!(state.scale, 1.0);
        assert_eq!(state.cx, 0.5);
        assert_eq!(state.cy, 0.5);
        assert_eq!(state.velocity, 0.0);
    }

    #[test]
    fn reaches_full_scale_at_the_click() {
        let track = click_track();
        let plan = crate::plan_auto_zoom(&track, &crate::AutoZoomOptions::default());
        let mut state = CameraState::default();
        camera_at(&plan, 2.0, &mut state);
        assert!((state.scale - 1.38).abs() < 1e-6);
    }

    fn segment_with(effect: Option<ezdit_model::ZoomEffect>) -> ZoomSegment {
        ZoomSegment {
            id: "z1".into(),
            start: 0.0,
            end: 4.0,
            scale: 2.0,
            focus: ezdit_model::ZoomFocus {
                mode: ezdit_model::ZoomFocusMode::Fixed,
                x: 0.25,
                y: 0.75,
            },
            spotlight: None,
            ease: Some(ZoomEase::Spring),
            effect,
            ramp_in: Some(0.5),
            ramp_out: Some(0.5),
            clicks: None,
            focus_width: None,
            focus_height: None,
            extra: serde_json::Map::new(),
        }
    }

    fn plan_with(segments: Vec<ZoomSegment>, default_effect: ezdit_model::ZoomEffect) -> ZoomPlan {
        ZoomPlan {
            default_effect,
            segments,
            keyframes: Vec::new(),
            duration: 4.0,
            cursor: crate::types::CursorPath::default(),
        }
    }

    #[test]
    fn tilt_follows_the_zoom_envelope_and_returns_to_flat() {
        let plan = plan_with(
            vec![segment_with(Some(ezdit_model::ZoomEffect::Tilt3d))],
            ezdit_model::ZoomEffect::Classic,
        );
        let mut state = CameraState::default();
        camera_at(&plan, 2.0, &mut state);
        assert_eq!(state.effect, ezdit_model::ZoomEffect::Tilt3d);
        assert!(state.scale > 1.9 && state.weight > 0.99, "{state:?}");
        assert!(state.perspective > 0.0);
        assert!(state.tilt_x != 0.0 || state.tilt_y != 0.0, "{state:?}");
        // Back at the segment edge the zoom is 1× and the tilt is exactly flat.
        camera_at(&plan, 0.0, &mut state);
        assert_eq!(state.scale, 1.0);
        assert_eq!(
            (state.tilt_x, state.tilt_y, state.perspective),
            (0.0, 0.0, 0.0)
        );
        camera_at(&plan, 3.999, &mut state);
        assert!(state.perspective == 0.0 || state.weight < 0.01, "{state:?}");
    }

    #[test]
    fn segment_without_override_inherits_the_plan_default_effect() {
        let plan = plan_with(vec![segment_with(None)], ezdit_model::ZoomEffect::Dynamic3d);
        let mut state = CameraState::default();
        camera_at(&plan, 2.0, &mut state);
        assert_eq!(state.effect, ezdit_model::ZoomEffect::Dynamic3d);
        assert!(state.perspective > 0.0);

        let classic = plan_with(vec![segment_with(None)], ezdit_model::ZoomEffect::Classic);
        camera_at(&classic, 2.0, &mut state);
        assert_eq!(state.effect, ezdit_model::ZoomEffect::Classic);
        assert_eq!(
            (state.tilt_x, state.tilt_y, state.perspective),
            (0.0, 0.0, 0.0)
        );
    }

    #[test]
    fn every_effect_produces_distinct_camera_dynamics() {
        use ezdit_model::ZoomEffect;
        let mut states = Vec::new();
        for effect in ZoomEffect::ALL {
            let plan = plan_with(vec![segment_with(Some(effect))], ZoomEffect::Classic);
            let mut state = CameraState::default();
            camera_at(&plan, 2.0, &mut state);
            assert!(state.scale > 1.9, "{effect:?} fully zoomed: {state:?}");
            states.push((effect, state));
        }
        let get = |effect: ZoomEffect| {
            states
                .iter()
                .find(|(candidate, _)| *candidate == effect)
                .map(|(_, state)| *state)
                .expect("sampled every effect")
        };
        // Classic stays perfectly flat at full zoom.
        let classic = get(ZoomEffect::Classic);
        assert_eq!(
            (classic.tilt_x, classic.tilt_y, classic.tilt_z),
            (0.0, 0.0, 0.0)
        );
        assert_eq!(classic.bg_scale, 1.0);
        assert_eq!(classic.lens_distortion, 0.0);
        // Parallax owns the deepest background counter-pan + blur in the set.
        let parallax = get(ZoomEffect::Dynamic3d);
        // Focus sits left of centre (x=0.25): the window leans left, the
        // background counter-pans right, and the far plane scales + blurs.
        assert!(parallax.bg_offset_x > 0.02 && parallax.window_offset_x < -0.01);
        assert!(parallax.bg_scale > 1.05 && parallax.bg_blur_boost > 0.4);
        assert!(parallax.tilt_z.abs() > 0.03);
        // Stage owns the strongest pitch at this off-centre focus.
        let stage = get(ZoomEffect::Tilt3d);
        assert!(stage.tilt_x.abs() > parallax.tilt_x.abs());
        assert!((stage.perspective - 2.1).abs() < 1e-9);
        // Dolly cranes: window drifts up, background trails down.
        let dolly = get(ZoomEffect::Dolly);
        assert!(dolly.window_offset_y < -0.01 && dolly.bg_offset_y > 0.0);
        // Lens is the only optical state.
        let lens = get(ZoomEffect::Lens);
        assert!(lens.lens_distortion > 0.15 && lens.lens_vignette > 0.4);
        for (effect, state) in &states {
            if *effect != ZoomEffect::Lens {
                assert_eq!(state.lens_distortion, 0.0, "{effect:?} must not distort");
            }
            if *effect != ZoomEffect::Classic {
                assert!(state.perspective > 0.0, "{effect:?} must tilt: {state:?}");
            }
        }
        // Float sways: same segment, different instant, different pose.
        let plan = plan_with(
            vec![segment_with(Some(ZoomEffect::Float))],
            ZoomEffect::Classic,
        );
        let mut state = CameraState::default();
        camera_at(&plan, 2.0, &mut state);
        let (x1, y1, z1) = (state.tilt_x, state.tilt_y, state.tilt_z);
        camera_at(&plan, 2.9, &mut state);
        assert!(
            (x1 - state.tilt_x).abs() + (y1 - state.tilt_y).abs() + (z1 - state.tilt_z).abs()
                > 0.01
        );
    }

    #[test]
    fn keyframes_start_and_end_at_identity() {
        let track = click_track();
        let plan = crate::plan_auto_zoom(&track, &crate::AutoZoomOptions::default());
        assert_eq!(plan.keyframes.first().map(|frame| frame.scale), Some(1.0));
        assert_eq!(plan.keyframes.last().map(|frame| frame.scale), Some(1.0));
    }
}
