//! Custom-painted timeline art: ruler ticks.
//!
//! These are pure [`Shape`] builders handed to `canvas_with`, so the ruler paints in one draw
//! call and never allocates element nodes for every tick.

use ezdit_editor::{RulerTick, time_to_x};
use rune::shape::Path;
use rune::{Color, Shape};

/// Ruler tick marks.
#[must_use]
pub fn ruler_shape(
    [width, height]: [f32; 2],
    ticks: &[RulerTick],
    scroll_left: f64,
    pixels_per_second: f64,
    label_width: f64,
    major: Color,
    minor: Color,
) -> Shape {
    let mut shape = Shape::new();
    for tick in ticks {
        let x = (label_width + time_to_x(tick.time, pixels_per_second) - scroll_left) as f32;
        if x < label_width as f32 - 1.0 || x > width + 1.0 {
            continue;
        }
        if tick.major {
            shape = shape.line(
                [x, height - 11.0],
                [x, height],
                1.0,
                rune::LineCap::Butt,
                major,
            );
        } else {
            shape = shape.line(
                [x, height - 4.0],
                [x, height],
                1.0,
                rune::LineCap::Butt,
                minor,
            );
        }
    }
    shape
}

/// Smoothstep easing used by the fade curves: `0` at 0, `1` at 1, flat at both ends.
#[must_use]
pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Points of the fade-in envelope across a clip of `width` x `height`: starts silent at the
/// bottom-left corner and eases up to full height at `fade_in_px`.
#[must_use]
pub fn fade_in_points(width: f32, height: f32, fade_in_px: f64) -> Vec<[f32; 2]> {
    let fade = (fade_in_px as f32).clamp(0.0, width.max(0.0));
    const SEGMENTS: usize = 14;
    (0..=SEGMENTS)
        .map(|i| {
            let t = i as f32 / SEGMENTS as f32;
            [t * fade, height * (1.0 - smoothstep(t))]
        })
        .collect()
}

/// Points of the fade-out envelope: full height until `width - fade_out_px`, easing down to
/// silence at the bottom-right corner.
#[must_use]
pub fn fade_out_points(width: f32, height: f32, fade_out_px: f64) -> Vec<[f32; 2]> {
    let fade = (fade_out_px as f32).clamp(0.0, width.max(0.0));
    const SEGMENTS: usize = 14;
    (0..=SEGMENTS)
        .map(|i| {
            let t = i as f32 / SEGMENTS as f32;
            [width - fade + t * fade, height * smoothstep(t)]
        })
        .collect()
}

/// The fade envelope painted on a clip: a shaded ramp over each fading edge plus a crisp
/// curve stroke along the envelope. Zero-length fades paint nothing.
#[must_use]
pub fn fade_shape(
    width: f32,
    height: f32,
    fade_in_px: f64,
    fade_out_px: f64,
    fill: Color,
    line: Color,
) -> Shape {
    let mut shape = Shape::new();
    if width <= 0.0 || height <= 0.0 {
        return shape;
    }
    let in_points = fade_in_points(width, height, fade_in_px);
    if fade_in_px > 0.5 {
        let mut polygon = vec![[0.0, 0.0]];
        polygon.extend(in_points.iter().copied());
        polygon.push([in_points.last().map_or(0.0, |p| p[0]), 0.0]);
        shape = shape.fill(polygon, fill);
        let path = points_to_path(&in_points);
        shape = shape.stroke_path(&path, 1.5, rune::LineCap::Round, line);
    }
    let out_points = fade_out_points(width, height, fade_out_px);
    if fade_out_px > 0.5 {
        let start_x = out_points.first().map_or(width, |p| p[0]);
        let mut polygon = vec![[start_x, 0.0]];
        polygon.extend(out_points.iter().copied());
        polygon.push([width, 0.0]);
        shape = shape.fill(polygon, fill);
        let path = points_to_path(&out_points);
        shape = shape.stroke_path(&path, 1.5, rune::LineCap::Round, line);
    }
    shape
}

/// Embedded-audio waveform graph for a clip tile: one vertical bar per
/// pixel column, aggregated (max amplitude) from neighbouring peaks and
/// centred vertically in a `width` x `height` box. Silent buckets still
/// paint a 1px tick so speech gaps stay readable. Empty peaks or a
/// degenerate box paint nothing.
#[must_use]
pub fn waveform_shape(width: f32, height: f32, peaks: &[f64], color: Color) -> Shape {
    let mut shape = Shape::new();
    if width <= 0.0 || height <= 0.0 || peaks.is_empty() {
        return shape;
    }
    let columns = (width.ceil() as usize).clamp(1, peaks.len());
    let centre = height / 2.0;
    for column in 0..columns {
        let from = column * peaks.len() / columns;
        let to = ((column + 1) * peaks.len() / columns).max(from + 1);
        let amplitude = peaks.get(from..to.min(peaks.len())).map_or(0.0, |window| {
            window
                .iter()
                .map(|peak| peak.clamp(0.0, 1.0))
                .fold(0.0_f64, f64::max)
        }) as f32;
        let half = (amplitude * centre).max(0.5);
        let x = if columns == 1 {
            width / 2.0
        } else {
            column as f32 * (width - 1.0) / (columns - 1).max(1) as f32
        };
        shape = shape.line(
            [x, centre - half],
            [x, centre + half],
            1.0,
            rune::LineCap::Butt,
            color,
        );
    }
    shape
}

fn points_to_path(points: &[[f32; 2]]) -> Path {
    let mut path = Path::new();
    for (index, point) in points.iter().enumerate() {
        path = if index == 0 {
            path.move_to(*point)
        } else {
            path.line_to(*point)
        };
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_editor::build_ticks;

    #[test]
    fn ruler_skips_ticks_left_of_the_labels() {
        let ticks = build_ticks(20.0, 70.0, None);
        let shape = ruler_shape(
            [800.0, 28.0],
            &ticks,
            0.0,
            70.0,
            176.0,
            Color::WHITE,
            Color::WHITE,
        );
        assert!(!shape.ops.is_empty());
    }

    #[test]
    fn fade_curves_ease_between_silence_and_full_height() {
        let in_points = fade_in_points(200.0, 40.0, 100.0);
        assert_eq!(in_points[0], [0.0, 40.0], "fade-in starts silent (bottom)");
        let last = *in_points.last().expect("points");
        assert!(
            (last[0] - 100.0).abs() < 1e-4 && last[1].abs() < 1e-4,
            "ends at full height"
        );
        for pair in in_points.windows(2) {
            assert!(pair[1][0] >= pair[0][0] && pair[1][1] <= pair[0][1] + 1e-6);
        }
        let out_points = fade_out_points(200.0, 40.0, 100.0);
        assert_eq!(
            out_points[0],
            [100.0, 0.0],
            "fade-out starts at full height"
        );
        let last = *out_points.last().expect("points");
        assert!((last[0] - 200.0).abs() < 1e-4 && (last[1] - 40.0).abs() < 1e-4);
        // Oversized fades clamp to the clip width.
        let clamped = fade_in_points(200.0, 40.0, 9_999.0);
        assert!((clamped.last().expect("points")[0] - 200.0).abs() < 1e-4);
    }

    #[test]
    fn waveform_shape_paints_bars_and_stays_empty_without_peaks() {
        assert!(waveform_shape(100.0, 20.0, &[], Color::WHITE).is_empty());
        assert!(waveform_shape(0.0, 20.0, &[0.5], Color::WHITE).is_empty());
        let peaks = [0.0, 0.25, 1.0, 0.5, 2.0];
        let shape = waveform_shape(100.0, 20.0, &peaks, Color::WHITE);
        assert!(!shape.is_empty(), "peaks paint a waveform");
        // More peaks than pixels still paint one bar per column.
        let dense: Vec<f64> = (0..500).map(|i| i as f64 / 500.0).collect();
        assert!(!waveform_shape(40.0, 12.0, &dense, Color::WHITE).is_empty());
    }

    #[test]
    fn fade_shape_is_empty_without_fades_and_paints_with_them() {
        let none = fade_shape(200.0, 40.0, 0.0, 0.0, Color::BLACK, Color::WHITE);
        assert!(none.is_empty(), "zero fades paint nothing");
        let faded = fade_shape(200.0, 40.0, 70.0, 70.0, Color::BLACK, Color::WHITE);
        assert!(!faded.is_empty(), "non-zero fades shade both ramps");
        let only_in = fade_shape(200.0, 40.0, 70.0, 0.0, Color::BLACK, Color::WHITE);
        assert!(!only_in.is_empty());
    }
}
