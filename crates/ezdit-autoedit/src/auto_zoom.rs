//! Auto-zoom planning and application.
//!
//! Clicks are grouped into shots and each shot becomes an editable [`ZoomSegment`] on the
//! Effects lane. [`plan_auto_zoom`] also samples a camera track so preview, export and thumbnails
//! all agree. [`zoom_segments_for_clip`] remaps recording-time blocks onto a timeline clip and
//! [`apply_auto_zoom_to_project`] appends them without touching user-authored blocks.

use std::collections::HashSet;

use ezdit_core::{ClipId, MouseButton, TelemetryEvent, TelemetryTrack};
use ezdit_model::{Clip, Project, ZoomEase, ZoomFocus, ZoomFocusMode, ZoomSegment, ZoomSpotlight};
use serde::{Deserialize, Serialize};

use crate::camera::{build_camera_keyframes, track_duration};
use crate::cursor::{CursorOptions, build_cursor_path};
use crate::types::{clamp, clamp01};

/// Options for auto-zoom planning.
///
/// Defaults mirror the reference implementation: 3 s click clusters, 12% breathing room,
/// 1.15×/1.25×/1.38× zoom depths, 1 s lead-in and tail.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoZoomOptions {
    /// Maximum gap between clicks in one shot, seconds.
    pub cluster_gap: f64,
    /// Fraction of the zoomed viewport reserved as breathing room.
    pub margin: f64,
    /// Smallest automatic zoom.
    pub min_scale: f64,
    /// Middle automatic zoom.
    pub mid_scale: f64,
    /// Deepest automatic zoom.
    pub max_scale: f64,
    /// Lead-in before the first click, seconds.
    pub lead_in: f64,
    /// Tail after the last click, seconds.
    pub tail: f64,
    /// Extra time at full scale for very short clusters, seconds.
    pub min_hold: f64,
    /// Minimum wide shot between two zooms before they merge into a pan.
    pub wide_gap: f64,
    /// Clicks this close to an explicit recording end are ignored.
    pub stop_guard: f64,
    /// A press that moves farther than this is a drag, not a click.
    pub drag_distance: f64,
    /// A press held longer than this is not a click.
    pub press_duration: f64,
    /// Buttons that count as zoom triggers.
    pub buttons: Vec<MouseButton>,
    /// Recording duration; trailing Stop-button clicks are dropped when set.
    pub end_time: Option<f64>,
    /// Camera keyframes per second.
    pub sample_rate: f64,
    /// Extra keyframes before the first zoom.
    pub pre_roll: f64,
    /// Extra keyframes after the last zoom.
    pub post_roll: f64,
}

impl Default for AutoZoomOptions {
    fn default() -> Self {
        Self {
            cluster_gap: 3.0,
            margin: 0.12,
            min_scale: 1.15,
            mid_scale: 1.25,
            max_scale: 1.38,
            lead_in: 1.0,
            tail: 1.0,
            min_hold: 0.0,
            wide_gap: 1.5,
            stop_guard: 1.0,
            drag_distance: 0.02,
            press_duration: 0.6,
            buttons: vec![MouseButton::Left, MouseButton::Right],
            end_time: None,
            sample_rate: 120.0,
            pre_roll: 1.0,
            post_roll: 0.5,
        }
    }
}

/// How generated blocks treat the spotlight.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AutoZoomSpotlight {
    /// Keep the planner's spotlight state (disabled by default).
    #[default]
    Planner,
    /// Force the default spotlight on.
    Default,
    /// Force the spotlight off.
    Off,
    /// Use explicit values.
    Custom(ZoomSpotlight),
}

/// Options for applying an auto-zoom plan to a project.
#[derive(Clone, Debug, Default)]
pub struct ApplyAutoZoomOptions {
    /// Spotlight handling for generated blocks.
    pub spotlight: AutoZoomSpotlight,
    /// Ease override for generated blocks.
    pub ease: Option<ZoomEase>,
    /// Replace this clip's previously generated blocks instead of appending.
    pub replace_existing: bool,
}

/// A project with the generated blocks applied.
#[derive(Clone, Debug)]
pub struct AutoZoomApplyResult {
    /// The project with the new blocks, or the unchanged input.
    pub project: Project,
    /// Number of blocks appended in this call.
    pub added: usize,
}

/// Error returned when a requested clip does not exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoZoomError {
    /// The clip id was not found in the project.
    UnknownClip(String),
}

impl std::fmt::Display for AutoZoomError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownClip(id) => write!(
                formatter,
                "Auto-zoom: the clip \"{id}\" is not in this project. Pick another clip and try again."
            ),
        }
    }
}

impl std::error::Error for AutoZoomError {}

/// Default spotlight applied when generation forces one on.
const DEFAULT_SPOTLIGHT: ZoomSpotlight = ZoomSpotlight {
    enabled: true,
    dim: 0.55,
    radius: 0.55,
    feather: 0.35,
};

/// One raw click that survived drag / HUD / dedupe filtering.
#[derive(Clone, Copy, Debug)]
struct RawClick {
    t: f64,
    x: f64,
    y: f64,
}

/// A cluster of clicks that share one zoom block.
#[derive(Clone, Debug)]
struct ClickShot {
    clicks: Vec<RawClick>,
    bounds: crate::types::Bounds,
}

/// Rounded scale depths used by the planner.
#[derive(Clone, Copy, Debug)]
struct ScaleOptions {
    min_scale: f64,
    mid_scale: f64,
    max_scale: f64,
    margin: f64,
}

fn point_bounds(x: f64, y: f64) -> crate::types::Bounds {
    crate::types::Bounds {
        x,
        y,
        w: 0.0,
        h: 0.0,
    }
}

fn union_bounds(a: crate::types::Bounds, b: crate::types::Bounds) -> crate::types::Bounds {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.w).max(b.x + b.w);
    let bottom = (a.y + a.h).max(b.y + b.h);
    crate::types::Bounds {
        x,
        y,
        w: right - x,
        h: bottom - y,
    }
}

fn bounds_of(clicks: &[RawClick]) -> crate::types::Bounds {
    let Some(first) = clicks.first() else {
        return crate::types::Bounds {
            x: 0.5,
            y: 0.5,
            w: 0.0,
            h: 0.0,
        };
    };
    let mut bounds = crate::types::Bounds {
        x: first.x,
        y: first.y,
        w: 0.0,
        h: 0.0,
    };
    for click in &clicks[1..] {
        bounds = union_bounds(bounds, point_bounds(click.x, click.y));
    }
    bounds
}

fn fits_at(bounds: crate::types::Bounds, scale: f64, margin: f64) -> bool {
    let usable = (1.0 / scale.max(1.0)) * (1.0 - clamp01(margin));
    bounds.w <= usable && bounds.h <= usable
}

fn pick_scale(bounds: crate::types::Bounds, options: &ScaleOptions) -> f64 {
    let mut depths = [options.max_scale, options.mid_scale, options.min_scale]
        .into_iter()
        .filter(|scale| scale.is_finite() && *scale >= 1.0)
        .collect::<Vec<_>>();
    depths.sort_by(|a, b| b.total_cmp(a));
    depths.dedup();
    for depth in depths {
        if fits_at(bounds, depth, options.margin) {
            return depth;
        }
    }
    options.min_scale.max(1.0)
}

fn clamp_center(x: f64, y: f64, scale: f64) -> (f64, f64) {
    let half = 0.5_f64.min(0.5 / scale.max(1.0));
    let cx = clamp(if x.is_finite() { x } else { 0.5 }, half, 1.0 - half);
    let cy = clamp(if y.is_finite() { y } else { 0.5 }, half, 1.0 - half);
    (cx, cy)
}

fn is_in_hud(track: &TelemetryTrack, t: f64, x: f64, y: f64) -> bool {
    let Some(rects) = track.hud_rects.as_ref() else {
        return false;
    };
    if rects.is_empty() {
        return false;
    }
    let mut candidate = None;
    for rect in rects {
        if !rect.t.is_finite() || rect.t > t + 0.35 {
            break;
        }
        candidate = Some(*rect);
    }
    let Some(rect) = candidate else {
        return false;
    };
    let padding = 0.005;
    x >= rect.x - padding
        && x <= rect.x + rect.w + padding
        && y >= rect.y - padding
        && y <= rect.y + rect.h + padding
}

fn button_allowed(options: &AutoZoomOptions, button: MouseButton) -> bool {
    options.buttons.contains(&button)
}

/// Button slot index for the small pending-press table.
const fn button_index(button: MouseButton) -> usize {
    match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

fn extract_clicks(track: &TelemetryTrack, options: &AutoZoomOptions) -> Vec<RawClick> {
    let end_time = track_duration(track, options.end_time);
    // Without an explicit duration, a trailing click is a real click, not a Stop press.
    let stop_at = options
        .end_time
        .map_or(f64::INFINITY, |_| end_time - options.stop_guard.max(0.0));
    let press_duration = options.press_duration.max(0.05);
    let drag_distance = options.drag_distance.max(0.0);
    let mut pending: [Option<RawClick>; 3] = [None; 3];
    let mut clicks = Vec::new();

    for event in &track.events {
        match event {
            TelemetryEvent::Down { t, x, y, button } => {
                if !button_allowed(options, *button) {
                    continue;
                }
                if !t.is_finite() || !x.is_finite() || !y.is_finite() {
                    continue;
                }
                pending[button_index(*button)] = Some(RawClick {
                    t: *t,
                    x: *x,
                    y: *y,
                });
            }
            TelemetryEvent::Up { t, x, y, button } => {
                let Some(press) = pending[button_index(*button)].take() else {
                    continue;
                };
                let held = t - press.t;
                let moved = ((x - press.x).powi(2) + (y - press.y).powi(2)).sqrt();
                if held > press_duration || moved > drag_distance {
                    continue;
                }
                if press.t > stop_at {
                    continue;
                }
                if is_in_hud(track, press.t, press.x, press.y) {
                    continue;
                }
                clicks.push(press);
            }
            _ => {}
        }
    }

    clicks.sort_by(|a, b| a.t.total_cmp(&b.t));

    // Fold double clicks into one shot: two presses at the same place in <350 ms.
    let mut deduped: Vec<RawClick> = Vec::with_capacity(clicks.len());
    for click in clicks {
        if let Some(previous) = deduped.last() {
            let gap = click.t - previous.t;
            let moved = ((click.x - previous.x).powi(2) + (click.y - previous.y).powi(2)).sqrt();
            if gap < 0.35 && moved < 0.02 {
                continue;
            }
        }
        deduped.push(click);
    }
    deduped
}

fn cluster_clicks(
    clicks: &[RawClick],
    cluster_gap: f64,
    min_scale: f64,
    margin: f64,
) -> Vec<ClickShot> {
    let mut shots: Vec<ClickShot> = Vec::new();
    for click in clicks {
        let can_join = match shots.last() {
            Some(current) => match current.clicks.last() {
                Some(last) => click.t - last.t,
                None => f64::INFINITY,
            },
            None => f64::INFINITY,
        };
        if can_join > cluster_gap {
            shots.push(ClickShot {
                clicks: vec![*click],
                bounds: bounds_of(&[*click]),
            });
            continue;
        }
        let Some(current) = shots.last_mut() else {
            continue;
        };
        let union = union_bounds(current.bounds, point_bounds(click.x, click.y));
        if fits_at(union, min_scale, margin) {
            current.clicks.push(*click);
            current.bounds = union;
        } else {
            shots.push(ClickShot {
                clicks: vec![*click],
                bounds: bounds_of(&[*click]),
            });
        }
    }
    shots
}

fn segment_from_shot(
    shot: &ClickShot,
    index: usize,
    options: &AutoZoomOptions,
    scales: &ScaleOptions,
) -> ZoomSegment {
    let (Some(first), Some(last)) = (shot.clicks.first(), shot.clicks.last()) else {
        return ZoomSegment {
            id: format!("zoom-{index}").into(),
            start: 0.0,
            end: 0.0,
            scale: 1.0,
            focus: ZoomFocus::default(),
            spotlight: None,
            ease: Some(ZoomEase::Spring),
            effect: None,
            ramp_in: Some(0.0),
            ramp_out: Some(0.0),
            clicks: Some(0),
            focus_width: Some(0.0),
            focus_height: Some(0.0),
            extra: serde_json::Map::new(),
        };
    };

    let scale = pick_scale(shot.bounds, scales);
    let lead_in = options.lead_in.max(0.0);
    let tail = options.tail.max(0.05);
    let min_hold = options.min_hold.max(0.0);
    let start = (first.t - lead_in).max(0.0);
    // Reach full scale exactly at the first click, even when the clip starts near 0.
    let ramp_in = (first.t - start).max(0.0);
    let hold_end = last.t.max(first.t + min_hold);
    let end = hold_end + tail;
    let (cx, cy) = clamp_center(
        shot.bounds.x + shot.bounds.w / 2.0,
        shot.bounds.y + shot.bounds.h / 2.0,
        scale,
    );

    ZoomSegment {
        id: format!("zoom-{index}").into(),
        start,
        end,
        scale,
        focus: ZoomFocus {
            mode: ZoomFocusMode::Auto,
            x: cx,
            y: cy,
        },
        spotlight: Some(ZoomSpotlight {
            enabled: false,
            dim: 0.55,
            radius: 0.55,
            feather: 0.35,
        }),
        ease: Some(ZoomEase::Spring),
        effect: None,
        ramp_in: Some(ramp_in),
        ramp_out: Some(tail),
        clicks: Some(shot.clicks.len() as u32),
        focus_width: Some(shot.bounds.w),
        focus_height: Some(shot.bounds.h),
        extra: serde_json::Map::new(),
    }
}

fn merge_close_segments(mut segments: Vec<ZoomSegment>, wide_gap: f64) -> Vec<ZoomSegment> {
    let mut merged: Vec<ZoomSegment> = Vec::with_capacity(segments.len());
    for segment in segments.drain(..) {
        let Some(previous) = merged.last_mut() else {
            merged.push(segment);
            continue;
        };
        if segment.start - previous.end > wide_gap {
            merged.push(segment);
            continue;
        }
        let previous_clicks = f64::from(previous.clicks.unwrap_or(0).max(1));
        let next_clicks = f64::from(segment.clicks.unwrap_or(0).max(1));
        let total = previous_clicks + next_clicks;
        if segment.end >= previous.end {
            previous.ramp_out = segment.ramp_out.or(previous.ramp_out);
        }
        previous.end = previous.end.max(segment.end);
        previous.scale = previous.scale.min(segment.scale);
        let (cx, cy) = clamp_center(
            (previous.focus.x * previous_clicks + segment.focus.x * next_clicks) / total,
            (previous.focus.y * previous_clicks + segment.focus.y * next_clicks) / total,
            previous.scale,
        );
        previous.focus = ZoomFocus {
            mode: previous.focus.mode,
            x: cx,
            y: cy,
        };
        previous.focus_width = Some(
            previous
                .focus_width
                .unwrap_or(0.0)
                .max(segment.focus_width.unwrap_or(0.0)),
        );
        previous.focus_height = Some(
            previous
                .focus_height
                .unwrap_or(0.0)
                .max(segment.focus_height.unwrap_or(0.0)),
        );
        previous.clicks = Some(total as u32);
    }
    merged
}

fn resolve_scale_options(options: &AutoZoomOptions) -> ScaleOptions {
    let min_scale = clamp(options.min_scale, 1.01, 5.0);
    let mid_scale = options.mid_scale.max(min_scale);
    let max_scale = options.max_scale.max(mid_scale);
    ScaleOptions {
        min_scale,
        mid_scale: mid_scale.min(max_scale),
        max_scale,
        margin: clamp01(options.margin),
    }
}

/// Detects clicks, groups them into shots and returns editable zoom regions. No camera sampling.
#[must_use]
pub fn build_zoom_segments(track: &TelemetryTrack, options: &AutoZoomOptions) -> Vec<ZoomSegment> {
    let clicks = extract_clicks(track, options);
    if clicks.is_empty() {
        return Vec::new();
    }
    let scales = resolve_scale_options(options);
    let cluster_gap = options.cluster_gap.max(0.1);
    let shots = cluster_clicks(&clicks, cluster_gap, scales.min_scale, scales.margin);
    let segments = shots
        .iter()
        .enumerate()
        .map(|(index, shot)| segment_from_shot(shot, index, options, &scales))
        .collect();
    merge_close_segments(segments, options.wide_gap.max(0.0))
}

/// Plans zoom blocks and a sampled camera from input telemetry.
#[must_use]
pub fn plan_auto_zoom(track: &TelemetryTrack, options: &AutoZoomOptions) -> crate::types::ZoomPlan {
    let segments = build_zoom_segments(track, options);
    let rate = clamp(options.sample_rate, 24.0, 480.0);
    let cursor = build_cursor_path(
        track,
        &CursorOptions {
            sample_rate: rate.max(120.0),
            ..CursorOptions::default()
        },
    );
    let keyframes = build_camera_keyframes(track, &segments, options, &cursor);
    crate::types::ZoomPlan {
        default_effect: ezdit_model::ZoomEffect::Classic,
        segments,
        keyframes,
        duration: track_duration(track, options.end_time),
        cursor,
    }
}

fn block_prefix(clip_id: &ClipId) -> String {
    format!("zoom-{}-{}-", clip_id.as_str().len(), clip_id.as_str())
}

fn block_id(clip_id: &ClipId, index: usize) -> String {
    format!("{}{index}", block_prefix(clip_id))
}

fn resolve_spotlight(option: AutoZoomSpotlight) -> Option<ZoomSpotlight> {
    match option {
        AutoZoomSpotlight::Planner => None,
        AutoZoomSpotlight::Default => Some(DEFAULT_SPOTLIGHT),
        AutoZoomSpotlight::Off => Some(ZoomSpotlight {
            enabled: false,
            ..DEFAULT_SPOTLIGHT
        }),
        AutoZoomSpotlight::Custom(spotlight) => Some(ZoomSpotlight {
            enabled: spotlight.enabled,
            dim: clamp01(spotlight.dim),
            radius: clamp(spotlight.radius, 0.0, 1.0),
            feather: clamp01(spotlight.feather),
        }),
    }
}

fn same_spotlight(a: Option<&ZoomSpotlight>, b: Option<&ZoomSpotlight>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.enabled == b.enabled
                && a.dim == b.dim
                && a.radius == b.radius
                && a.feather == b.feather
        }
        _ => false,
    }
}

/// Compares authored block values, ignoring `id` (which is only a key).
fn same_block(a: &ZoomSegment, b: &ZoomSegment) -> bool {
    a.start == b.start
        && a.end == b.end
        && a.scale == b.scale
        && a.focus.mode == b.focus.mode
        && a.focus.x == b.focus.x
        && a.focus.y == b.focus.y
        && a.ease == b.ease
        && a.ramp_in == b.ramp_in
        && a.ramp_out == b.ramp_out
        && a.clicks == b.clicks
        && a.focus_width == b.focus_width
        && a.focus_height == b.focus_height
        && same_spotlight(a.spotlight.as_ref(), b.spotlight.as_ref())
}

/// Remaps zoom blocks authored in recording time onto one timeline clip.
///
/// The offset is `clip.start - clip.source_in`; partially visible blocks are clamped and blocks
/// outside the clip window are dropped. Returns an empty list when the clip is not visible.
#[must_use]
pub fn zoom_segments_for_clip(segments: &[ZoomSegment], clip: &Clip) -> Vec<ZoomSegment> {
    zoom_segments_for_clip_with_options(segments, clip, &ApplyAutoZoomOptions::default())
}

/// Remaps zoom blocks onto a clip, applying spotlight and ease overrides.
#[must_use]
pub fn zoom_segments_for_clip_with_options(
    segments: &[ZoomSegment],
    clip: &Clip,
    options: &ApplyAutoZoomOptions,
) -> Vec<ZoomSegment> {
    let duration = clip.duration;
    let window_start = clip.start;
    let window_end = clip.start + duration;
    if !window_start.is_finite()
        || !duration.is_finite()
        || duration <= 0.0
        || !window_end.is_finite()
    {
        return Vec::new();
    }

    let source_in = if clip.source_in.is_finite() {
        clip.source_in
    } else {
        0.0
    };
    let offset = window_start - source_in;
    let spotlight = resolve_spotlight(options.spotlight);
    let mut result = Vec::with_capacity(segments.len());

    for (index, segment) in segments.iter().enumerate() {
        let start = segment.start + offset;
        let end = segment.end + offset;
        if !start.is_finite() || !end.is_finite() {
            continue;
        }
        let visible_start = start.max(window_start);
        let visible_end = end.min(window_end);
        if visible_end <= visible_start {
            continue;
        }
        // Keep the camera envelope aligned to the original click time when a clip trims into a
        // block: the visible portion of the ramp is all that remains.
        let trimmed_start = visible_start - start;
        let trimmed_end = end - visible_end;
        let ramp_in = segment.ramp_in.map(|ramp| (ramp - trimmed_start).max(0.0));
        let ramp_out = segment.ramp_out.map(|ramp| (ramp - trimmed_end).max(0.0));
        result.push(ZoomSegment {
            id: block_id(&clip.id, index).into(),
            start: visible_start,
            end: visible_end,
            scale: segment.scale,
            focus: segment.focus,
            spotlight: spotlight.or(segment.spotlight),
            ease: Some(options.ease.or(segment.ease).unwrap_or(ZoomEase::Spring)),
            effect: segment.effect,
            ramp_in,
            ramp_out,
            clicks: segment.clicks,
            focus_width: segment.focus_width,
            focus_height: segment.focus_height,
            extra: segment.extra.clone(),
        });
    }

    result.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.end.total_cmp(&b.end)));
    result
}

fn remove_clip_blocks(blocks: &[ZoomSegment], clip_id: &ClipId) -> Vec<ZoomSegment> {
    let prefix = block_prefix(clip_id);
    blocks
        .iter()
        .filter(|block| !block.id.as_str().starts_with(&prefix))
        .cloned()
        .collect()
}

/// Applies a zoom plan to a project, returning the project unchanged when nothing moves.
///
/// Returns the input unchanged when `clip_id` is missing; use
/// [`apply_auto_zoom_with_options`] when the caller needs to surface
/// [`AutoZoomError::UnknownClip`].
#[must_use]
pub fn apply_auto_zoom_to_project(
    project: &Project,
    clip_id: &ClipId,
    plan: &crate::types::ZoomPlan,
) -> Project {
    apply_auto_zoom_with_options(project, clip_id, plan, &ApplyAutoZoomOptions::default())
        .map_or_else(|_| project.clone(), |result| result.project)
}

/// Generates auto-zoom for one clip with explicit options.
///
/// Blocks that already exist with the same values (ignoring id) are not added twice, and
/// user-authored blocks are never modified.
pub fn apply_auto_zoom_with_options(
    project: &Project,
    clip_id: &ClipId,
    plan: &crate::types::ZoomPlan,
    options: &ApplyAutoZoomOptions,
) -> Result<AutoZoomApplyResult, AutoZoomError> {
    let clip = project
        .find_clip(clip_id)
        .ok_or_else(|| AutoZoomError::UnknownClip(clip_id.as_str().to_owned()))?;

    let generated = zoom_segments_for_clip_with_options(&plan.segments, clip, options);
    let existing = project.zooms.clone().unwrap_or_default();
    let mut kept = if options.replace_existing {
        remove_clip_blocks(&existing, clip_id)
    } else {
        existing.clone()
    };
    let removed = kept.len() != existing.len();
    let mut taken: HashSet<String> = kept.iter().map(|block| block.id.to_string()).collect();
    let mut added = 0_usize;

    for segment in generated {
        if kept.iter().any(|block| same_block(block, &segment)) {
            continue;
        }
        let mut id = segment.id.to_string();
        if taken.contains(&id) {
            let base = id.clone();
            let mut suffix = 2_u32;
            loop {
                id = format!("{base}-{suffix}");
                if !taken.contains(&id) {
                    break;
                }
                suffix += 1;
            }
        }
        taken.insert(id.clone());
        let mut block = segment;
        block.id = id.into();
        kept.push(block);
        added += 1;
    }

    if added == 0 && !removed {
        return Ok(AutoZoomApplyResult {
            project: project.clone(),
            added: 0,
        });
    }
    kept.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(AutoZoomApplyResult {
        project: Project {
            zooms: Some(kept),
            ..project.clone()
        },
        added,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::test_support::{
        assert_case, case, cases, click, click_track, clip_with_window, screen_track, telemetry,
    };
    use serde_json::{Value, json};

    #[test]
    fn plan_matches_reference_shape() {
        let track = click_track();
        let plan = plan_auto_zoom(&track, &AutoZoomOptions::default());
        assert_eq!(plan.duration, 2.08);
        assert_eq!(plan.segments.len(), 1);
        let segment = &plan.segments[0];
        assert_eq!(segment.start, 1.0);
        assert_eq!(segment.end, 3.0);
        assert_eq!(segment.scale, 1.38);
        assert_eq!(plan.keyframes.len(), 421);
    }

    #[test]
    fn empty_track_makes_an_empty_plan() {
        let track = telemetry(Vec::<TelemetryEvent>::new());
        let plan = plan_auto_zoom(&track, &AutoZoomOptions::default());
        assert!(plan.segments.is_empty());
        assert!(plan.keyframes.is_empty());
        assert_eq!(plan.duration, 0.0);
    }

    #[test]
    fn clicks_outside_a_clip_are_dropped() {
        let track = telemetry(click(2.0, 0.5, 0.5));
        let plan = plan_auto_zoom(&track, &AutoZoomOptions::default());
        let clip = clip_with_window(10.0, 4.0, 20.0);
        assert!(zoom_segments_for_clip(&plan.segments, &clip).is_empty());
    }

    #[test]
    fn apply_appends_and_is_idempotent() {
        let track = click_track();
        let plan = plan_auto_zoom(&track, &AutoZoomOptions::default());
        let mut project = Project::blank("project".into(), "Project");
        project
            .tracks
            .push(screen_track(clip_with_window(0.0, 0.0, 27.0)));
        let first = apply_auto_zoom_to_project(&project, &ClipId::from("clip-screen"), &plan);
        assert_eq!(first.zooms.as_ref().map(Vec::len), Some(1));
        let second = apply_auto_zoom_to_project(&first, &ClipId::from("clip-screen"), &plan);
        assert_eq!(second.zooms.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn unknown_clip_is_an_error() {
        let project = Project::blank("project".into(), "Project");
        let error = apply_auto_zoom_with_options(
            &project,
            &ClipId::from("missing"),
            &crate::types::ZoomPlan::default(),
            &ApplyAutoZoomOptions::default(),
        );
        assert_eq!(
            error.map(|result| result.added),
            Err(AutoZoomError::UnknownClip("missing".into()))
        );
    }

    fn value_of<T: serde::Serialize>(value: &T) -> Value {
        serde_json::to_value(value).unwrap_or(Value::Null)
    }

    fn plan_summary(plan: &crate::types::ZoomPlan, keyframes: bool) -> Value {
        if !keyframes {
            return json!({
                "segments": value_of(&plan.segments),
                "keyframes": value_of(&plan.keyframes),
                "duration": plan.duration,
            });
        }
        let count = plan.keyframes.len();
        let first = plan.keyframes.iter().take(5).copied().collect::<Vec<_>>();
        let last = plan
            .keyframes
            .iter()
            .skip(count.saturating_sub(5))
            .copied()
            .collect::<Vec<_>>();
        json!({
            "duration": plan.duration,
            "segments": value_of(&plan.segments),
            "keyframeCount": count,
            "firstKeyframes": value_of(&first),
            "lastKeyframes": value_of(&last),
        })
    }

    #[test]
    fn golden_auto_zoom() {
        let fixture = cases("autoedit-autoZoom");
        let track = click_track();

        let reference_options = AutoZoomOptions {
            min_scale: 1.25,
            mid_scale: 1.5,
            max_scale: 1.8,
            ..AutoZoomOptions::default()
        };
        let plan = plan_auto_zoom(&track, &reference_options);
        assert_case(
            &plan_summary(&plan, true),
            &case(&fixture, "planAutoZoom")["output"],
            "planAutoZoom",
        );

        let custom_track = telemetry(click(4.0, 0.5, 0.5));
        let custom = plan_auto_zoom(
            &custom_track,
            &AutoZoomOptions {
                lead_in: 0.5,
                tail: 2.0,
                ..reference_options.clone()
            },
        );
        let mut far_events = click(2.0, 0.3, 0.4);
        far_events.extend(click(12.0, 0.7, 0.6));
        let far_apart = plan_auto_zoom(
            &telemetry(far_events),
            &AutoZoomOptions {
                end_time: Some(20.0),
                ..reference_options.clone()
            },
        );
        let empty = plan_auto_zoom(&telemetry(Vec::<TelemetryEvent>::new()), &reference_options);
        assert_case(
            &json!({
                "customSegments": value_of(&custom.segments),
                "farApartSegments": value_of(&far_apart.segments),
                "empty": plan_summary(&empty, false),
            }),
            &case(&fixture, "options")["output"],
            "options",
        );

        let times = [0.0, 1.0, 2.0, 3.0, 4.0];
        let mut states = Vec::with_capacity(times.len());
        let mut state = crate::types::CameraState::default();
        for time in times {
            crate::camera_at(&plan, time, &mut state);
            states.push(value_of(&state));
        }
        let sweep_track = telemetry(crate::types::test_support::sweep(0.1, 0.9, 0.0, 3.0));
        assert_case(
            &json!({
                "camera": states,
                "sampled": times
                    .iter()
                    .map(|time| value_of(&crate::sample_camera_at(&plan.keyframes, *time)))
                    .collect::<Vec<_>>(),
                "keyframes": value_of(&plan.keyframes),
                "durations": [
                    track_duration(&track, None),
                    track_duration(&sweep_track, None),
                ],
            }),
            &case(&fixture, "cameraAt")["output"],
            "cameraAt",
        );

        let clip = clip_with_window(0.0, 0.0, 27.0);
        let segments_for_clip = zoom_segments_for_clip(&plan.segments, &clip);
        let mut project = Project::blank("project".into(), "Project");
        project.tracks.push(screen_track(clip));
        let applied = apply_auto_zoom_with_options(
            &project,
            &ClipId::from("clip-screen"),
            &plan,
            &ApplyAutoZoomOptions::default(),
        );
        let expected = &case(&fixture, "applyToProject")["output"];
        assert_case(
            &value_of(&segments_for_clip),
            &expected["segmentsForClip"],
            "segmentsForClip",
        );
        let applied = applied.unwrap_or(AutoZoomApplyResult {
            project: project.clone(),
            added: 0,
        });
        assert_case(
            &json!({
                "zooms": value_of(&applied.project.zooms),
                "added": applied.added,
            }),
            &json!({
                "zooms": expected["applied"]["project"]["zooms"].clone(),
                "added": expected["applied"]["added"].clone(),
            }),
            "applied",
        );
    }
}
