//! Small building blocks shared by the dialog cards.
//!
//! These are presentational only: callers own state and pass handlers, exactly like
//! [`crate::ui`]. Keeping the status/progress/stat vocabulary in one place stops the export,
//! captions and voiceover dialogs from drifting apart as later cards wire them up.

use rune::tok::TextStyle;
use rune::{Color, El, col, el, row, text};

use crate::theme::palette;

/// A section heading in the dialog body.
pub fn section(label: impl Into<String>) -> El {
    text(label.into())
        .font(TextStyle::new(10.0, 600.0).tracking(0.9))
        .color(palette().faint)
        .truncate()
}

/// A labelled field wrapper.
pub fn field(label: impl Into<String>, control: El) -> El {
    col()
        .w_full()
        .gap(4.0)
        .child(
            text(label.into())
                .font(TextStyle::new(10.5, 520.0))
                .color(palette().muted)
                .truncate(),
        )
        .child(control)
}

/// A raised stat cell: caption label above a monospaced value.
pub fn stat(label: impl Into<String>, value: impl Into<String>) -> El {
    let p = palette();
    col()
        .grow(1.0)
        .min_w(0.0)
        .padding(8.0)
        .gap(4.0)
        .child(
            text(label.into())
                .font(TextStyle::new(9.5, 600.0).tracking(0.7))
                .color(p.faint)
                .truncate(),
        )
        .child(
            text(value.into())
                .font(TextStyle::new(11.5, 480.0).mono())
                .color(p.ink)
                .truncate(),
        )
}

/// A row of stat cells separated by hairlines.
pub fn stat_row(cells: Vec<El>) -> El {
    let mut strip = row().w_full().radius(6.0).border(1.0, palette().line);
    let count = cells.len();
    for (index, cell) in cells.into_iter().enumerate() {
        if index > 0 {
            strip = strip.child(el().w(1.0).h_full().fill(palette().line));
        }
        strip = strip.child(cell);
    }
    if count == 0 {
        strip = strip.h(1.0);
    }
    strip
}

/// Wraps a control in a stable key so headless tests and scripts can target it.
///
/// [`crate::ui`] primitives do not take a key; wrapping keeps the label/role on the inner
/// element while giving the automation tree one predictable handle.
pub fn keyed(id: &str, child: El) -> El {
    el().key(id).items_center().child(child)
}

/// A soft informational panel.
pub fn note(message: impl Into<String>) -> El {
    let p = palette();
    col()
        .w_full()
        .padding(9.0)
        .radius(6.0)
        .fill(p.surface)
        .border(1.0, p.line)
        .child(
            text(message.into())
                .font(TextStyle::new(10.5, 430.0))
                .color(p.faint)
                .wrap(),
        )
}

/// A status/tone alert panel.
pub fn alert(message: impl Into<String>, tone: Color) -> El {
    el().w_full()
        .padding(9.0)
        .radius(6.0)
        .fill(tone.alpha(0.12))
        .border(1.0, tone.alpha(0.35))
        .child(
            text(message.into())
                .font(TextStyle::new(10.5, 450.0))
                .color(tone)
                .wrap(),
        )
}

/// A live dot used beside a phase label.
pub fn dot(tone: Color) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(tone)
}

/// A progress bar with a value label. `ratio` is clamped to `0..=1`.
///
/// The fill rides a short spring so updates arriving at ~20 Hz (export) or on
/// yt-dlp percentage steps read as continuous motion; the label shows tenths
/// of a percent so the number itself does not appear to jump.
pub fn progress_bar(id: &'static str, label: impl Into<String>, ratio: f64) -> El {
    let p = palette();
    let ratio = ratio.clamp(0.0, 1.0);
    let percent_text = if ratio >= 0.9995 {
        "100%".to_owned()
    } else {
        format!("{:.1}%", ratio * 100.0)
    };
    col()
        .key(id)
        .role("progressbar")
        .label(label)
        .range_value(ratio * 100.0, 0.0, 100.0)
        .w_full()
        .gap(6.0)
        .child(
            row().w_full().justify_between().child(
                text(percent_text)
                    .font(TextStyle::new(12.0, 500.0).mono())
                    .color(p.ink),
            ),
        )
        .child(
            el().w_full().h(4.0).radius(2.0).fill(p.raised).child(
                el().w_frac(ratio as f32)
                    .h(4.0)
                    .radius(2.0)
                    .fill(p.steel)
                    .motion(crate::theme::motion::CONTROL),
            ),
        )
}

/// A two-line choice tile used by export presets and codecs.
#[allow(clippy::too_many_arguments)]
pub fn option_tile<S: 'static>(
    id: String,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    selected: bool,
    enabled: bool,
    on_press: impl Fn(&mut S) + 'static,
) -> El {
    let p = palette();
    let title = title.into();
    let subtitle = subtitle.into();
    let mut tile = col()
        .key(id)
        .role("radio")
        .label(title.clone())
        .checked(selected)
        .focusable(enabled)
        .grow(1.0)
        .min_w(0.0)
        .padding(8.0)
        .gap(2.0)
        .radius(6.0)
        .fill(if selected { p.steel_soft } else { p.surface })
        .border(1.0, if selected { p.steel_dim } else { p.line })
        .motion(crate::theme::motion::CONTROL)
        .child(
            text(title)
                .font(TextStyle::new(11.5, 500.0))
                .color(if enabled { p.ink } else { p.ghost })
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(TextStyle::new(10.0, 430.0))
                .color(if enabled { p.faint } else { p.ghost })
                .truncate(),
        );
    if enabled {
        tile = tile
            .hover_fill(p.hover)
            .press_scale(0.99)
            .on_press(move |s| on_press(s));
    }
    tile
}

/// Formats a byte count for humans, matching the PWA's `formatBytes`.
pub fn bytes(value: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = value as f64;
    if value < KIB {
        return format!("{} B", value.round() as u64);
    }
    if value < KIB * KIB {
        return format!("{:.1} KB", value / KIB);
    }
    if value < KIB * KIB * KIB {
        return format!("{:.1} MB", value / (KIB * KIB));
    }
    format!("{:.2} GB", value / (KIB * KIB * KIB))
}

/// Formats seconds as `m:ss`.
pub fn clock(seconds: f64) -> String {
    let safe = seconds.max(0.0);
    let minutes = (safe / 60.0).floor() as u64;
    let secs = (safe % 60.0).floor() as u64;
    format!("{minutes}:{secs:02}")
}

/// Formats seconds as `m:ss.s` for voiceover takes.
pub fn clock_precise(seconds: f64) -> String {
    let safe = seconds.max(0.0);
    format!("{:.1}s", safe)
}

/// A human ETA for the export and captions progress rows.
pub fn eta(seconds: Option<f64>) -> String {
    match seconds {
        Some(value) if value.is_finite() && value >= 0.0 => {
            if value < 1.0 {
                "almost done".to_string()
            } else if value < 60.0 {
                format!("{}s left", value.ceil() as u64)
            } else {
                let minutes = (value / 60.0).floor() as u64;
                let rest = (value % 60.0).ceil() as u64;
                format!("{minutes}m {rest}s left")
            }
        }
        _ => "estimating…".to_string(),
    }
}

/// `value / total` as a `0..=1` ratio. Zero totals read as complete.
pub fn ratio(value: u64, total: u64) -> f64 {
    if total == 0 {
        1.0
    } else {
        (value as f64 / total as f64).clamp(0.0, 1.0)
    }
}
