//! Pure timeline viewport geometry: zoom mapping, spring integration and scroll clamping.
//!
//! Everything here is framework-free and unit-tested; the view code only reads the results.
//! Scroll offsets are measured from the start of the clip content, so `scroll_left = 0` puts
//! timeline zero directly after the label column.

use ezdit_editor::TrackLayout;
use ezdit_editor::timeline_math::{
    MAX_PIXELS_PER_SECOND, MIN_PIXELS_PER_SECOND, RULER_HEIGHT, TIMELINE_TOOLBAR_HEIGHT,
};
use ezdit_model::{Track, TrackKind};

/// Name prefix shared by the generated click and typing sound tracks.
pub const SFX_TRACK_PREFIX: &str = "SFX";

/// Stiffness of the zoom and scroll springs (1/s²).
pub const SPRING_STIFFNESS: f64 = 210.0;
/// Damping of the zoom and scroll springs (1/s).
pub const SPRING_DAMPING: f64 = 28.0;
/// Below this distance a spring snaps to its target and stops animating.
pub const SPRING_REST: f64 = 0.05;

/// Maps pixels per second onto the toolbar slider's `0..=1` range logarithmically.
#[must_use]
pub fn zoom_fraction(pixels_per_second: f64) -> f64 {
    let ratio = MAX_PIXELS_PER_SECOND / MIN_PIXELS_PER_SECOND;
    let safe = pixels_per_second.clamp(MIN_PIXELS_PER_SECOND, MAX_PIXELS_PER_SECOND);
    (safe / MIN_PIXELS_PER_SECOND).ln() / ratio.ln()
}

/// The inverse of [`zoom_fraction`].
#[must_use]
pub fn pixels_per_second_at(fraction: f64) -> f64 {
    let ratio = MAX_PIXELS_PER_SECOND / MIN_PIXELS_PER_SECOND;
    let safe = fraction.clamp(0.0, 1.0);
    MIN_PIXELS_PER_SECOND * ratio.powf(safe)
}

/// One semi-implicit spring step. `dt` is clamped so a stalled frame cannot explode.
#[must_use]
pub fn spring_step(current: f64, velocity: f64, target: f64, dt: f64) -> (f64, f64) {
    let dt = if dt.is_finite() {
        dt.clamp(0.0, 1.0 / 30.0)
    } else {
        0.0
    };
    let velocity = if velocity.is_finite() { velocity } else { 0.0 };
    let target = if target.is_finite() { target } else { current };
    let acceleration = (target - current) * SPRING_STIFFNESS - velocity * SPRING_DAMPING;
    let next_velocity = velocity + acceleration * dt;
    (current + next_velocity * dt, next_velocity)
}

/// Live-offset sentinel for a playhead that falls outside the track viewport: the element is
/// parked far off-screen (and clipped by its container) instead of being clamped to an edge,
/// so it can never bleed into the track-header column or wrap around the viewport.
pub const HIDDEN_PLAYHEAD_X: f32 = -10_000.0;

/// The playhead's viewport x if it lies strictly inside the track content area
/// (`header_width <= x <= viewport_width`), else `None`.
///
/// A playhead scrolled left of the content area must be hidden, never drawn over the fixed
/// track-header column, and never clamped/wrapped to an edge. When the viewport is not known
/// yet (`viewport_width <= header_width`, e.g. before the first layout) there is nothing to
/// clip against, so the raw coordinate passes through.
#[must_use]
pub fn track_viewport_x(x: f64, viewport_width: f64, header_width: f64) -> Option<f64> {
    if !x.is_finite() {
        return None;
    }
    if !(viewport_width.is_finite() && viewport_width > header_width) {
        return Some(x);
    }
    if x < header_width || x > viewport_width {
        None
    } else {
        Some(x)
    }
}

/// Keeps a scroll offset inside its scrollable range.
#[must_use]
pub fn clamp_scroll(value: f64, content: f64, viewport: f64) -> f64 {
    let max = (content - viewport).max(0.0);
    if !value.is_finite() {
        return 0.0;
    }
    value.clamp(0.0, max)
}

/// Zoom that fits the whole project in the visible lane width, with a small breathing margin.
#[must_use]
pub fn fit_pixels_per_second(duration: f64, visible_width: f64) -> f64 {
    let seconds = if duration.is_finite() {
        duration.max(0.1)
    } else {
        0.1
    };
    let width = if visible_width.is_finite() {
        visible_width.max(1.0)
    } else {
        1.0
    };
    ((width - 24.0).max(40.0) / seconds).clamp(MIN_PIXELS_PER_SECOND, MAX_PIXELS_PER_SECOND)
}

/// Whether a track is a generated sound-effect track (clicks or typing).
#[must_use]
pub fn is_sfx_track(track: &Track) -> bool {
    track.kind == TrackKind::Audio && track.name.trim().starts_with(SFX_TRACK_PREFIX)
}

/// Collapses every generated SFX track into one row so clicks and typing share a single lane.
///
/// The first SFX row keeps its position and height; every later SFX row is folded into it and the
/// rows below move up by the removed heights. Section offsets and the total height shrink to
/// match, so the lane stack ends flush with the last visible row.
#[must_use]
pub fn merge_sfx_rows(mut layout: TrackLayout, tracks: &[Track]) -> TrackLayout {
    if tracks.iter().filter(|track| is_sfx_track(track)).count() < 2 {
        return layout;
    }
    let mut rows = Vec::with_capacity(layout.rows.len());
    let mut merged_top = None;
    let mut removed = 0.0;
    for row in layout.rows.drain(..) {
        let sfx = tracks
            .iter()
            .any(|track| track.id == row.track_id && is_sfx_track(track));
        if sfx {
            if merged_top.is_none() {
                merged_top = Some(row.top);
                rows.push(row);
            } else {
                removed += row.height;
            }
        } else {
            let mut row = row;
            if merged_top.is_some_and(|top| row.top > top) {
                row.top -= removed;
            }
            rows.push(row);
        }
    }
    if removed > 0.0 {
        layout.audio_height = (layout.audio_height - removed).max(0.0);
        layout.bottom_top -= removed;
        layout.captions_top -= removed;
        layout.total_height -= removed;
    }
    layout.rows = rows;
    layout
}

/// Moves the `AUDIO` strip above the audio track rows, mirroring how the `VIDEO`
/// strip already sits above the video rows, and collapses the empty divider gap
/// between the video and audio groups so `AUDIO` sits flush below the last video row.
#[must_use]
pub fn audio_strip_above_audio_rows(mut layout: TrackLayout) -> TrackLayout {
    let divider_gap = (layout.audio_top - layout.divider_top).max(0.0);
    let strip_height = layout.captions_top - layout.bottom_top;
    if strip_height > 0.0 {
        let strip_top = layout.divider_top;
        for row in &mut layout.rows {
            if row.kind == TrackKind::Audio {
                row.top = row.top - divider_gap + strip_height;
            }
        }
        layout.bottom_top = strip_top;
        layout.audio_top = strip_top + strip_height;
    } else if divider_gap > 0.0 {
        for row in &mut layout.rows {
            if row.kind == TrackKind::Audio {
                row.top -= divider_gap;
            }
        }
        layout.audio_top -= divider_gap;
        layout.bottom_top -= divider_gap;
    }
    if divider_gap > 0.0 {
        layout.captions_top -= divider_gap;
        layout.total_height -= divider_gap;
    }
    layout
}

/// The exact stacked lane height: layout rows plus any extra the unified TEXT lane
/// needs beyond the captions row already counted in `layout.total_height`.
///
/// This deliberately has no phantom padding: `scroll_top` may only reach
/// `content_height - viewport_height`, so the last row can never reveal empty space.
#[must_use]
pub fn content_height(layout: &TrackLayout, extra_height: f64) -> f64 {
    layout.total_height + extra_height
}

// ---------------------------------------------------------------------------------------------
// Unified TEXT lane (captions + keystrokes share one lane, packed into sub-rows)
// ---------------------------------------------------------------------------------------------

/// Smallest height of the unified TEXT lane (one sub-row of pills).
pub const TEXT_LANE_MIN_HEIGHT: f64 = 30.0;
/// Vertical padding above and below the TEXT pills.
pub const TEXT_PAD_Y: f64 = 3.0;
/// Height of one TEXT pill when the lane packs several sub-rows.
pub const TEXT_PILL_HEIGHT: f64 = 20.0;
/// Gap between stacked TEXT sub-rows.
pub const TEXT_PILL_GAP: f64 = 4.0;

/// Greedily packs time spans into sub-rows so overlapping blocks never obscure each other.
///
/// Spans are considered in start order (ties broken by end, then input order for stability);
/// each span takes the first sub-row whose last block ends at or before its start. Returns the
/// sub-row index per input span (in input order) plus the number of sub-rows used (at least 1).
#[must_use]
pub fn pack_text_rows(spans: &[(f64, f64)]) -> (Vec<usize>, usize) {
    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|&a, &b| {
        spans[a]
            .0
            .total_cmp(&spans[b].0)
            .then_with(|| spans[a].1.total_cmp(&spans[b].1))
            .then_with(|| a.cmp(&b))
    });
    let mut rows = vec![0usize; spans.len()];
    let mut row_ends: Vec<f64> = Vec::new();
    for index in order {
        let (start, end) = spans[index];
        let row = row_ends
            .iter()
            .position(|&last_end| last_end <= start + 1e-9)
            .unwrap_or_else(|| {
                row_ends.push(end);
                row_ends.len() - 1
            });
        if row_ends[row] < end {
            row_ends[row] = end;
        }
        rows[index] = row;
    }
    (rows, row_ends.len().max(1))
}

/// Height of the unified TEXT lane for a given number of packed sub-rows.
#[must_use]
pub fn text_lane_height(rows: usize) -> f64 {
    if rows <= 1 {
        TEXT_LANE_MIN_HEIGHT
    } else {
        let rows = rows as f64;
        2.0 * TEXT_PAD_Y + rows * TEXT_PILL_HEIGHT + (rows - 1.0) * TEXT_PILL_GAP
    }
}

/// `(y, height)` of a TEXT pill inside its lane for sub-row `row` of `rows`.
#[must_use]
pub fn text_pill_rect(row: usize, rows: usize, lane_height: f64) -> (f64, f64) {
    if rows <= 1 {
        (TEXT_PAD_Y, (lane_height - 2.0 * TEXT_PAD_Y).max(1.0))
    } else {
        (
            TEXT_PAD_Y + row as f64 * (TEXT_PILL_HEIGHT + TEXT_PILL_GAP),
            TEXT_PILL_HEIGHT,
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Fade pins on clips
// ---------------------------------------------------------------------------------------------

/// Diameter of a clip's fade pin in points.
pub const FADE_PIN_SIZE: f32 = 12.0;
/// Distance of the fade pins from the clip's top edge.
pub const FADE_PIN_TOP: f32 = 2.0;

/// Pin centres for a clip of `width` points: fade-in sits `fade_in_px` from the left edge,
/// fade-out sits `fade_out_px` from the right edge. Centres stay inside the clip so a zero
/// fade still leaves a grabbable handle at the corner.
#[must_use]
pub fn fade_pin_centers(width: f32, fade_in_px: f64, fade_out_px: f64) -> (f32, f32) {
    let half = FADE_PIN_SIZE * 0.5;
    if width <= FADE_PIN_SIZE {
        let centre = width * 0.5;
        return (centre, centre);
    }
    let in_x = (fade_in_px as f32).clamp(half, width - half);
    let out_x = (width - fade_out_px as f32).clamp(half, width - half);
    (in_x, out_x)
}

/// Raw (unclamped) fade duration after dragging a pin by `dx` points at `pixels_per_second`.
/// The caller clamps with [`ezdit_editor::clamp_fade`] against the other fade.
#[must_use]
pub fn fade_drag_value(origin_fade: f64, dx: f32, pixels_per_second: f64, is_start: bool) -> f64 {
    let pps = if pixels_per_second.is_finite() && pixels_per_second > 0.0 {
        pixels_per_second
    } else {
        1.0
    };
    let delta = f64::from(dx) / pps;
    if is_start {
        origin_fade + delta
    } else {
        origin_fade - delta
    }
}

// ---------------------------------------------------------------------------------------------
// Responsive auto-fit timeline height
// ---------------------------------------------------------------------------------------------

/// Height of the timeline panel's splitter hit target. This is height the panel
/// spends before the toolbar, so the auto-fit must count it or the TEXT lane at
/// the bottom edge is clipped by exactly this much.
pub const TIMELINE_SPLITTER_HEIGHT: f64 = crate::shell::PANEL_SPLITTER_HIT as f64;
/// Breathing room below the last lane when the timeline auto-fits the window.
pub const TIMELINE_BREATHING: f64 = 8.0;
/// The auto-fitted timeline never exceeds this fraction of the window height.
pub const TIMELINE_WINDOW_FRACTION: f64 = 0.62;
/// Vertical space the preview always keeps above the timeline.
pub const TIMELINE_PREVIEW_RESERVE: f64 = 280.0;
/// Floor for the auto-fitted timeline height.
pub const TIMELINE_AUTO_MIN: f64 = 200.0;

/// Height that shows every lane without vertical scrolling: splitter + toolbar + ruler +
/// lane stack + breathing room, capped at the tighter of [`TIMELINE_WINDOW_FRACTION`] of the
/// window and the window minus [`TIMELINE_PREVIEW_RESERVE`], then clamped to
/// `[TIMELINE_AUTO_MIN, TIMELINE_MAX]`. A non-positive window height means "unknown", so the
/// needed height wins.
#[must_use]
pub fn auto_timeline_height(content_height: f64, window_height: f32) -> f32 {
    let needed = TIMELINE_SPLITTER_HEIGHT
        + TIMELINE_TOOLBAR_HEIGHT
        + RULER_HEIGHT
        + content_height.max(0.0)
        + TIMELINE_BREATHING;
    let capped = if window_height.is_finite() && window_height > 0.0 {
        let window = f64::from(window_height);
        let ceiling = (window - TIMELINE_PREVIEW_RESERVE)
            .min(window * TIMELINE_WINDOW_FRACTION)
            .max(TIMELINE_AUTO_MIN);
        needed.min(ceiling)
    } else {
        needed
    };
    capped
        .max(TIMELINE_AUTO_MIN)
        .min(crate::theme::metrics::TIMELINE_MAX as f64) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playhead_x_is_clipped_to_the_track_content_area() {
        let header = 176.0;
        let viewport = 1000.0;
        // Inside the content area (header edge inclusive): drawn at its exact x.
        assert_eq!(track_viewport_x(176.0, viewport, header), Some(176.0));
        assert_eq!(track_viewport_x(500.0, viewport, header), Some(500.0));
        assert_eq!(track_viewport_x(1000.0, viewport, header), Some(1000.0));
        // Left of the content area: hidden, never clamped onto the header column and
        // never wrapped to the right edge.
        assert_eq!(track_viewport_x(175.9, viewport, header), None);
        assert_eq!(track_viewport_x(0.0, viewport, header), None);
        assert_eq!(track_viewport_x(-400.0, viewport, header), None);
        // Right of the viewport: hidden, not clamped to the last pixel.
        assert_eq!(track_viewport_x(1000.1, viewport, header), None);
        assert_eq!(track_viewport_x(f64::NAN, viewport, header), None);
        assert_eq!(track_viewport_x(f64::INFINITY, viewport, header), None);
        // Unknown viewport (before first layout): nothing to clip against yet.
        assert_eq!(track_viewport_x(120.0, 0.0, header), Some(120.0));
    }

    #[test]
    fn zoom_fraction_round_trips() {
        for fraction in [0.0, 0.25, 0.5, 0.8, 1.0] {
            let pixels = pixels_per_second_at(fraction);
            assert!((zoom_fraction(pixels) - fraction).abs() < 1e-9);
        }
        assert_eq!(pixels_per_second_at(-1.0), MIN_PIXELS_PER_SECOND);
        assert_eq!(pixels_per_second_at(2.0), MAX_PIXELS_PER_SECOND);
    }

    #[test]
    fn spring_settles_monotonically_toward_the_target() {
        let (mut value, mut velocity) = (100.0, 0.0);
        for _ in 0..240 {
            let (next, next_velocity) = spring_step(value, velocity, 400.0, 1.0 / 60.0);
            assert!(next >= value - 1e-6, "spring never overshoots backwards");
            (value, velocity) = (next, next_velocity);
        }
        assert!((value - 400.0).abs() < 0.5, "settles at the target");
    }

    #[test]
    fn spring_is_stable_for_long_frames() {
        let (value, velocity) = spring_step(0.0, 0.0, 100.0, 10.0);
        assert!(value.is_finite() && velocity.is_finite());
        assert!(value <= 100.0);
    }

    #[test]
    fn scroll_clamps_to_content() {
        assert_eq!(clamp_scroll(-4.0, 1000.0, 200.0), 0.0);
        assert_eq!(clamp_scroll(900.0, 1000.0, 200.0), 800.0);
        assert_eq!(clamp_scroll(50.0, 100.0, 200.0), 0.0);
        assert_eq!(clamp_scroll(f64::NAN, 100.0, 200.0), 0.0);
    }

    fn audio_track(id: &str, name: &str) -> Track {
        Track {
            id: ezdit_model::TrackId::from(id),
            kind: TrackKind::Audio,
            name: name.to_owned(),
            muted: false,
            locked: false,
            clips: Vec::new(),
            extra: Default::default(),
        }
    }

    #[test]
    fn content_height_is_exactly_the_stacked_rows() {
        let layout = ezdit_editor::layout_tracks(
            &[],
            ezdit_editor::TimelineDensityName::Normal,
            ezdit_editor::TimelineLaneVisibility::default(),
        );
        let expected = layout.total_height + 30.0;
        assert!(
            (content_height(&layout, 30.0) - expected).abs() < 1e-9,
            "no phantom padding is added past the last lane"
        );
    }

    #[test]
    fn sfx_rows_merge_into_one_clean_lane() {
        let tracks = [
            audio_track("track-sfx", "SFX"),
            audio_track("track-sfx-keys", "SFX · keys"),
        ];
        let layout = ezdit_editor::layout_tracks(
            &tracks,
            ezdit_editor::TimelineDensityName::Normal,
            ezdit_editor::TimelineLaneVisibility::default(),
        );
        assert_eq!(layout.rows.len(), 2);
        let merged = merge_sfx_rows(layout.clone(), &tracks);
        assert_eq!(merged.rows.len(), 1, "both SFX tracks share one row");
        assert_eq!(merged.rows[0].track_id.as_str(), "track-sfx");
        assert!(
            (merged.audio_height - merged.rows[0].height).abs() < 1e-9,
            "the lane keeps a single audio row height"
        );
        assert!(
            (merged.total_height - (layout.total_height - layout.rows[1].height)).abs() < 1e-9,
            "the removed row no longer contributes height"
        );
        assert!(
            (merged.captions_top - (layout.captions_top - layout.rows[1].height)).abs() < 1e-9,
            "lanes below move up by the removed height"
        );
    }

    #[test]
    fn text_rows_pack_overlaps_into_separate_subrows() {
        // Caption 1-3s and keystroke 2-2.5s overlap: different sub-rows.
        let (rows, count) = pack_text_rows(&[(1.0, 3.0), (2.0, 2.5), (5.0, 6.0)]);
        assert_eq!(count, 2);
        assert_ne!(rows[0], rows[1], "overlapping blocks never share a sub-row");
        assert_eq!(
            rows[2], rows[0],
            "a later block reuses the freed first sub-row"
        );
        // Adjacent (touching) blocks may share a sub-row.
        let (rows, count) = pack_text_rows(&[(0.0, 1.0), (1.0, 2.0)]);
        assert_eq!(count, 1);
        assert_eq!(rows, vec![0, 0]);
        // No blocks still reports one lane row.
        let (rows, count) = pack_text_rows(&[]);
        assert!(rows.is_empty());
        assert_eq!(count, 1);
    }

    #[test]
    fn text_lane_height_grows_with_subrows() {
        assert_eq!(text_lane_height(0), TEXT_LANE_MIN_HEIGHT);
        assert_eq!(text_lane_height(1), TEXT_LANE_MIN_HEIGHT);
        let two = text_lane_height(2);
        assert!(two > TEXT_LANE_MIN_HEIGHT);
        let (y0, h0) = text_pill_rect(0, 2, two);
        let (y1, h1) = text_pill_rect(1, 2, two);
        assert_eq!(h0, TEXT_PILL_HEIGHT);
        assert_eq!(h1, TEXT_PILL_HEIGHT);
        assert!(
            y1 >= y0 + h0 + TEXT_PILL_GAP - 1e-9,
            "sub-rows never overlap"
        );
        assert!(
            (y1 + h1 + TEXT_PAD_Y - two).abs() < 1e-9,
            "pills fit inside the lane"
        );
        let (_, single_h) = text_pill_rect(0, 1, TEXT_LANE_MIN_HEIGHT);
        assert_eq!(single_h, TEXT_LANE_MIN_HEIGHT - 2.0 * TEXT_PAD_Y);
    }

    #[test]
    fn fade_pins_sit_at_the_fade_edges_and_stay_inside_the_clip() {
        let (in_x, out_x) = fade_pin_centers(400.0, 70.0, 140.0);
        assert!(
            (in_x - 70.0).abs() < 1e-4,
            "fade-in pin at fade_in_px: {in_x}"
        );
        assert!(
            (out_x - 260.0).abs() < 1e-4,
            "fade-out pin at width-fade_out_px: {out_x}"
        );
        // Zero fades park the pins at the corners, still grabbable.
        let (in_x, out_x) = fade_pin_centers(400.0, 0.0, 0.0);
        assert!((in_x - FADE_PIN_SIZE * 0.5).abs() < 1e-4);
        assert!((out_x - (400.0 - FADE_PIN_SIZE * 0.5)).abs() < 1e-4);
        // Oversized fades clamp inside the clip.
        let (in_x, out_x) = fade_pin_centers(400.0, 10_000.0, 10_000.0);
        assert!(in_x <= 400.0 - FADE_PIN_SIZE * 0.5 && out_x >= FADE_PIN_SIZE * 0.5);
    }

    #[test]
    fn fade_drag_value_moves_with_the_pointer_direction() {
        // Dragging the fade-in pin right (70 px at 70 px/s) grows the fade by 1 s.
        assert!((fade_drag_value(0.5, 70.0, 70.0, true) - 1.5).abs() < 1e-9);
        // Dragging the fade-out pin left grows the fade-out.
        assert!((fade_drag_value(0.5, -70.0, 70.0, false) - 1.5).abs() < 1e-9);
        // Dragging either pin toward its clip edge shrinks toward zero (clamped by caller).
        assert!(fade_drag_value(0.5, -70.0, 70.0, true) < 0.0);
        assert!(fade_drag_value(1.0, 35.0, 70.0, true).is_finite());
    }

    #[test]
    fn audio_strip_sits_above_the_audio_rows() {
        let tracks = [
            Track {
                id: ezdit_model::TrackId::from("v1"),
                kind: TrackKind::Video,
                name: "Video 1".to_owned(),
                muted: false,
                locked: false,
                clips: Vec::new(),
                extra: Default::default(),
            },
            Track {
                id: ezdit_model::TrackId::from("a1"),
                kind: TrackKind::Audio,
                name: "Audio 1".to_owned(),
                muted: false,
                locked: false,
                clips: Vec::new(),
                extra: Default::default(),
            },
        ];
        let layout = ezdit_editor::layout_tracks(
            &tracks,
            ezdit_editor::TimelineDensityName::Normal,
            ezdit_editor::TimelineLaneVisibility::default(),
        );
        // The editor stacks the strip below the audio row; the reorder flips them.
        assert!(
            layout.bottom_top > layout.audio_top,
            "strip starts below audio"
        );
        let reordered = audio_strip_above_audio_rows(layout.clone());
        let divider_gap = layout.audio_top - layout.divider_top;
        let audio_row = reordered
            .rows
            .iter()
            .find(|row| row.track_id.as_str() == "a1")
            .expect("audio row");
        assert_eq!(
            reordered.bottom_top, layout.divider_top,
            "AUDIO strip sits flush below the last video row"
        );
        assert!(
            audio_row.top >= reordered.bottom_top,
            "Audio 1 renders below the AUDIO strip"
        );
        assert_eq!(
            audio_row.top,
            layout.divider_top + (layout.captions_top - layout.bottom_top),
            "the audio row sits directly below the AUDIO strip"
        );
        assert_eq!(reordered.captions_top, layout.captions_top - divider_gap);
        assert_eq!(reordered.total_height, layout.total_height - divider_gap);
    }

    #[test]
    fn auto_height_fits_every_lane_until_the_window_cap() {
        // Needed: 10 splitter + 36 toolbar + 28 ruler + 262 lanes + 8 breathing = 344.
        let fitted = auto_timeline_height(262.0, 900.0);
        assert!(
            (fitted - 344.0).abs() < 0.01,
            "fits content exactly: {fitted}"
        );
        // Small window: capped so the preview keeps its reserve (500 - 280 = 220).
        let capped = auto_timeline_height(262.0, 500.0);
        assert!((capped - 220.0).abs() < 0.01, "preview reserve: {capped}");
        // Larger window: the fraction cap is the tighter bound (800 * 0.62 = 496).
        let fraction = auto_timeline_height(10_000.0, 800.0);
        assert!((fraction - 496.0).abs() < 0.01, "62% of 800: {fraction}");
        // Tiny window: the 200 pt floor wins over the cap.
        assert_eq!(auto_timeline_height(262.0, 300.0), TIMELINE_AUTO_MIN as f32);
        // Unknown window height: needed height wins, clamped to the panel maximum.
        let huge = auto_timeline_height(10_000.0, 0.0);
        assert_eq!(huge, crate::theme::metrics::TIMELINE_MAX);
    }

    #[test]
    fn fit_never_leaves_the_supported_range() {
        assert_eq!(fit_pixels_per_second(0.0, 100_000.0), MAX_PIXELS_PER_SECOND);
        assert_eq!(
            fit_pixels_per_second(10_000.0, 100.0),
            MIN_PIXELS_PER_SECOND
        );
        let pps = fit_pixels_per_second(27.0, 1200.0);
        assert!(pps > MIN_PIXELS_PER_SECOND && pps < MAX_PIXELS_PER_SECOND);
    }
}
