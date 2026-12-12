//! Keystroke overlay math: style resolution, glyph spacing and chip layout.
//!
//! No platform APIs: the compositor measures text through a callback, so preview and export
//! rasterise exactly the same chips.

pub use ezdit_core::KeyLabelOs;
use ezdit_model::{KeystrokeChip, KeystrokeOverlayStyle, KeystrokePosition};
use serde::Serialize;

/// Overlay sizes are authored against the 1080p reference width.
pub const KEYSTROKE_REFERENCE_WIDTH: f64 = 1920.0;

/// Monospace stack used by the keystroke chips.
pub const KEYSTROKE_FONT_STACK: &str =
    "\"Geist Mono\", ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, monospace";

/// Default chip opacity when the overlay style does not set one.
pub const DEFAULT_KEYSTROKE_OPACITY: f64 = 0.92;

/// Resolved keystroke overlay style for a concrete canvas width.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedKeystrokeStyle {
    #[serde(serialize_with = "serialize_position")]
    pub position: KeystrokePosition,
    pub size: f64,
    pub opacity: f64,
    /// Resolved space-from-border in layout pixels for edge anchors
    /// (authored margin scaled to this canvas; centre anchors ignore it).
    pub margin: f64,
}

fn serialize_position<S>(position: &KeystrokePosition, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(keystroke_position_str(*position))
}

/// Returns the persisted `kebab-case` value of a keystroke position.
#[must_use]
pub fn keystroke_position_str(position: KeystrokePosition) -> &'static str {
    match position {
        KeystrokePosition::BottomLeft => "bottom-left",
        KeystrokePosition::BottomCenter => "bottom-center",
        KeystrokePosition::BottomRight => "bottom-right",
        KeystrokePosition::TopLeft => "top-left",
        KeystrokePosition::TopRight => "top-right",
        KeystrokePosition::TopCenter => "top-center",
        KeystrokePosition::MiddleLeft => "middle-left",
        KeystrokePosition::MiddleCenter => "middle-center",
        KeystrokePosition::MiddleRight => "middle-right",
    }
}

/// Graphite & Bone chip palette.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeystrokeTheme {
    pub text: &'static str,
    pub muted: &'static str,
    pub plate: &'static str,
    pub plate_stroke: &'static str,
}

/// Default keystroke chip theme.
pub const DEFAULT_KEYSTROKE_THEME: KeystrokeTheme = KeystrokeTheme {
    text: "#f2efe9",
    muted: "#ada79d",
    plate: "rgba(8, 8, 7, 0.74)",
    plate_stroke: "rgba(233, 228, 216, 0.14)",
};

/// Resolves the authored overlay style for a concrete canvas width.
#[must_use]
pub fn resolve_keystroke_style(
    style: Option<&KeystrokeOverlayStyle>,
    reference_width: f64,
) -> ResolvedKeystrokeStyle {
    let scale = reference_width.max(0.01) / KEYSTROKE_REFERENCE_WIDTH;
    let position = style.map_or(KeystrokePosition::BottomLeft, |style| style.position);
    let size = style.map_or(30.0, |style| style.size);
    let opacity = style.map_or(DEFAULT_KEYSTROKE_OPACITY, |style| style.opacity);
    let margin = style.map_or(ezdit_model::DEFAULT_KEYSTROKE_MARGIN, |style| {
        style.margin_value()
    });
    ResolvedKeystrokeStyle {
        position,
        size: (crate::math::clamp(size, 10.0, 120.0) * scale).max(6.0),
        opacity: crate::math::clamp(opacity, 0.0, 1.0),
        margin: margin * scale,
    }
}

/// Canvas font shorthand for a resolved overlay style.
#[must_use]
pub fn keystroke_font(style: &ResolvedKeystrokeStyle) -> String {
    format!("500 {}px {}", style.size, KEYSTROKE_FONT_STACK)
}

fn is_modifier_glyph(character: char) -> bool {
    matches!(character, '⌘' | '⌃' | '⌥' | '⇧' | '⌫' | '⏎')
}

/// Spaces out modifier glyphs so a shortcut reads as separate keys: `⌘K` becomes `⌘ K`.
///
/// Text without glyphs (`Ctrl+P`, `Enter`, `hello`) is untouched.
#[must_use]
pub fn display_keystroke_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut previous: Option<char> = None;
    for character in text.chars() {
        if let Some(previous) = previous
            && !out.ends_with(' ')
            && character != ' '
            && (is_modifier_glyph(previous) || is_modifier_glyph(character))
        {
            out.push(' ');
        }
        out.push(character);
        previous = Some(character);
    }
    out
}

fn modifier_label(token: &str, os: KeyLabelOs) -> Option<&'static str> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" | "⌃" => Some(os.ctrl()),
        "shift" | "⇧" => Some(os.shift()),
        "alt" | "option" | "opt" | "⌥" => Some(os.alt()),
        "meta" | "super" | "win" | "windows" | "cmd" | "command" | "⌘" => Some(os.meta()),
        _ => None,
    }
}

/// Rewrites a keystroke label for one OS: `Meta+Alt+Tab` becomes `⌘ ⌥ Tab` on macOS,
/// `Super+Alt+Tab` on Linux and `Win+Alt+Tab` on Windows.
///
/// Recognises word aliases (`Meta`, `Super`, `Win`, `Cmd`, `Command`, `Control`, `Ctrl`,
/// `Alt`, `Option`) and the macOS glyphs, so a chip recorded on one OS reads correctly on
/// another. Non-modifier keys are kept verbatim.
#[must_use]
pub fn format_keystroke_text(text: &str, os: KeyLabelOs) -> String {
    if text.is_empty() {
        return String::new();
    }
    let chunks: Vec<&str> = if text.contains('+') {
        text.split('+').collect()
    } else {
        vec![text]
    };
    let mut tokens: Vec<String> = Vec::new();
    for chunk in chunks {
        for word in chunk.split_whitespace() {
            let mut buffer = String::new();
            for character in word.chars() {
                if matches!(character, '⌘' | '⌃' | '⌥' | '⇧') {
                    if !buffer.is_empty() {
                        tokens.push(std::mem::take(&mut buffer));
                    }
                    tokens.push(character.to_string());
                } else {
                    buffer.push(character);
                }
            }
            if !buffer.is_empty() {
                tokens.push(buffer);
            }
        }
    }
    let mapped: Vec<String> = tokens
        .into_iter()
        .map(|token| modifier_label(&token, os).map_or(token, str::to_owned))
        .collect();
    let separator = if os == KeyLabelOs::MacOs { " " } else { "+" };
    mapped.join(separator)
}

/// Chips visible at `time` (`start <= t < end`).
#[must_use]
pub fn active_keystrokes(blocks: &[KeystrokeChip], time: f64) -> Vec<&KeystrokeChip> {
    blocks
        .iter()
        .filter(|block| time >= block.start && time < block.end)
        .collect()
}

fn edge_alpha(start: f64, end: f64, time: f64, fade: f64) -> f64 {
    let span = (end - start).max(0.001);
    let edge = fade.clamp(0.001, span / 2.0);
    if time < start + edge {
        return crate::math::clamp((time - start) / edge, 0.0, 1.0);
    }
    if time > end - edge {
        return crate::math::clamp((end - time) / edge, 0.0, 1.0);
    }
    1.0
}

/// Smallest edge fade of the active chips; `1` when nothing is visible (matching the reference).
#[must_use]
pub fn keystrokes_opacity_at(blocks: &[KeystrokeChip], time: f64, fade: f64) -> f64 {
    let mut opacity: f64 = 1.0;
    for block in blocks {
        if time < block.start || time >= block.end {
            continue;
        }
        opacity = opacity.min(edge_alpha(block.start, block.end, time, fade));
    }
    opacity
}

/// Caller-supplied text measurement in layout pixels.
pub type KeystrokeMeasure<'a> = dyn Fn(&str) -> f64 + 'a;

/// One laid-out chip.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct KeystrokeChipLayout<'a> {
    pub block: &'a KeystrokeChip,
    /// Display text after glyph spacing and truncation.
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub font_size: f64,
    pub padding_x: f64,
    pub padding_y: f64,
    pub radius: f64,
}

/// Options for [`layout_keystroke_chips`].
#[allow(missing_docs)]
pub struct KeystrokeLayoutOptions<'a> {
    pub canvas_width: f64,
    pub canvas_height: f64,
    pub scale: f64,
    pub max_chips: usize,
    pub margin_x: f64,
    pub margin_y: f64,
    pub max_width_ratio: f64,
    pub measure_text: &'a KeystrokeMeasure<'a>,
}

impl<'a> KeystrokeLayoutOptions<'a> {
    /// Creates options with the reference defaults and a measurement callback.
    #[must_use]
    pub fn new(
        canvas_width: f64,
        canvas_height: f64,
        measure_text: &'a KeystrokeMeasure<'a>,
    ) -> Self {
        Self {
            canvas_width,
            canvas_height,
            scale: 1.0,
            max_chips: 3,
            margin_x: 0.06,
            margin_y: 0.08,
            max_width_ratio: 0.46,
            measure_text,
        }
    }
}

fn truncate(text: &str, max_width: f64, measure: &KeystrokeMeasure<'_>) -> String {
    if measure(text) <= max_width {
        return text.to_owned();
    }
    let ellipsis = "…";
    let ellipsis_width = measure(ellipsis);
    let chars: Vec<char> = text.chars().collect();
    let mut low = 0usize;
    let mut high = chars.len();
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let candidate: String = chars[..middle].iter().collect();
        if measure(&candidate) + ellipsis_width <= max_width {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let prefix: String = chars[..low].iter().collect();
    format!("{}{}", prefix.trim_end(), ellipsis)
}

/// Lays out the visible chips.
///
/// Bottom anchors stack upward with the newest chip nearest the edge; top anchors stack downward.
/// Chips are centred or aligned to the left/right margin depending on `position`.
#[must_use]
pub fn layout_keystroke_chips<'a>(
    blocks: &'a [KeystrokeChip],
    style: &ResolvedKeystrokeStyle,
    options: &KeystrokeLayoutOptions<'_>,
) -> Vec<KeystrokeChipLayout<'a>> {
    if blocks.is_empty() {
        return Vec::new();
    }
    let canvas_width = options.canvas_width.max(1.0);
    let canvas_height = options.canvas_height.max(1.0);
    let scale = if options.scale > 0.0 {
        options.scale
    } else {
        1.0
    };
    let font_size = (style.size * scale).max(6.0);
    let padding_x = font_size * 0.62;
    let padding_y = font_size * 0.3;
    let height = font_size + padding_y * 2.0;
    let gap = font_size * 0.34;
    let radius = (font_size * 0.34).min(height / 2.0);
    let margin_x = options.margin_x.clamp(0.0, 0.45) * canvas_width;
    let margin_y = options.margin_y.clamp(0.0, 0.45) * canvas_height;
    let max_chip_width =
        (font_size * 4.0).max(options.max_width_ratio.clamp(0.1, 1.0) * canvas_width);
    let max_chips = options.max_chips.max(1);

    let measure = options.measure_text;
    let mut recent: Vec<&KeystrokeChip> = blocks.iter().collect();
    recent.sort_by(|a, b| a.start.total_cmp(&b.start));
    let keep_from = recent.len().saturating_sub(max_chips);
    let recent: Vec<&KeystrokeChip> = recent.split_off(keep_from);

    let align_x = style.position.align_x();
    let align_y = style.position.align_y();
    let centred = (align_x - 0.5).abs() < 0.01;
    let align_right = align_x > 0.75;
    let at_top = align_y < 0.25;
    let at_middle = (align_y - 0.5).abs() < 0.01;

    // Middle anchors centre the whole stack vertically (margin is an
    // edge-anchor concept and never un-centres the middle row).
    let stack_total = recent.len() as f64 * height + recent.len().saturating_sub(1) as f64 * gap;
    let middle_start = ((canvas_height - stack_total) / 2.0).max(0.0);
    // Space-from-border for edge anchors, clamped inside the canvas. The
    // proportional `margin_x`/`margin_y` options still bound dragged
    // (placement-override) chips above.
    let edge_x = style.margin.clamp(0.0, canvas_width);
    let edge_y = style.margin.clamp(0.0, canvas_height);

    let mut chips = Vec::with_capacity(recent.len());
    for (index, block) in recent.iter().rev().enumerate() {
        // A preview-dragged chip carries its own placement: uniform scale around its drop
        // point, and no part in the anchor stack offsets.
        if let Some(placement) = block.placement() {
            let scaled_size = (font_size * placement.scale).max(6.0);
            let scaled_padding_x = scaled_size * 0.62;
            let scaled_padding_y = scaled_size * 0.3;
            let scaled_height = scaled_size + scaled_padding_y * 2.0;
            let scaled_radius = (scaled_size * 0.34).min(scaled_height / 2.0);
            let scaled_max_width =
                (scaled_size * 4.0).max(options.max_width_ratio.clamp(0.1, 1.0) * canvas_width);
            let text = truncate(
                &display_keystroke_text(&block.text),
                scaled_max_width - scaled_padding_x * 2.0,
                measure,
            );
            let width = scaled_max_width.min(measure(&text) + scaled_padding_x * 2.0);
            let centre_x = placement.x * canvas_width;
            let centre_y = placement.y * canvas_height;
            let min_x = margin_x.min((canvas_width - width).max(0.0));
            let max_x = (canvas_width - margin_x - width).max(min_x);
            let min_y = margin_y.min((canvas_height - scaled_height).max(0.0));
            let max_y = (canvas_height - margin_y - scaled_height).max(min_y);
            chips.push(KeystrokeChipLayout {
                block,
                text,
                x: (centre_x - width / 2.0).clamp(min_x, max_x),
                y: (centre_y - scaled_height / 2.0).clamp(min_y, max_y),
                width,
                height: scaled_height,
                font_size: scaled_size,
                padding_x: scaled_padding_x,
                padding_y: scaled_padding_y,
                radius: scaled_radius,
            });
            continue;
        }
        let text = truncate(
            &display_keystroke_text(&block.text),
            max_chip_width - padding_x * 2.0,
            measure,
        );
        let width = max_chip_width.min(measure(&text) + padding_x * 2.0);
        let max_x = (canvas_width - width).max(0.0);
        let x = if centred {
            (canvas_width - width) / 2.0
        } else if align_right {
            canvas_width - edge_x - width
        } else {
            edge_x
        }
        .max(0.0)
        .min(max_x);
        let offset = index as f64 * (height + gap);
        let y = if at_top {
            edge_y + offset
        } else if at_middle {
            middle_start + offset
        } else {
            (canvas_height - edge_y - height - offset).max(0.0)
        };
        chips.push(KeystrokeChipLayout {
            block,
            text,
            x,
            y,
            width,
            height,
            font_size,
            padding_x,
            padding_y,
            radius,
        });
    }
    chips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_labels_follow_the_os() {
        for (os, ctrl, shift, alt, meta) in [
            (KeyLabelOs::MacOs, "⌃", "⇧", "⌥", "⌘"),
            (KeyLabelOs::Linux, "Ctrl", "Shift", "Alt", "Super"),
            (KeyLabelOs::Windows, "Ctrl", "Shift", "Alt", "Win"),
        ] {
            let mac = os == KeyLabelOs::MacOs;
            let combo = |first: &str, second: &str, key: &str| {
                if mac {
                    format!("{first} {second} {key}")
                } else {
                    format!("{first}+{second}+{key}")
                }
            };
            assert_eq!(
                format_keystroke_text("Ctrl+Shift+P", os),
                combo(ctrl, shift, "P")
            );
            assert_eq!(
                format_keystroke_text("Meta+Alt+Tab", os),
                combo(meta, alt, "Tab")
            );
            assert_eq!(
                format_keystroke_text("Alt+F4", os),
                if mac {
                    format!("{alt} F4")
                } else {
                    format!("{alt}+F4")
                }
            );
            // Standalone modifier presses still get a readable label.
            assert_eq!(format_keystroke_text("Meta", os), meta);
            assert_eq!(format_keystroke_text("Alt", os), alt);
            assert_eq!(format_keystroke_text("Control", os), ctrl);
            assert_eq!(format_keystroke_text("Shift", os), shift);
        }
    }

    #[test]
    fn mac_glyph_input_is_remapped_on_other_oses() {
        assert_eq!(format_keystroke_text("⌘⇧P", KeyLabelOs::MacOs), "⌘ ⇧ P");
        assert_eq!(
            format_keystroke_text("⌘⇧P", KeyLabelOs::Linux),
            "Super+Shift+P"
        );
        assert_eq!(
            format_keystroke_text("⌘⇧P", KeyLabelOs::Windows),
            "Win+Shift+P"
        );
    }

    fn chip(id: &str, start: f64) -> KeystrokeChip {
        KeystrokeChip {
            id: ezdit_model::KeystrokeId::from(id),
            start,
            end: start + 0.5,
            text: "Enter".to_owned(),
            kind: ezdit_model::KeystrokeKind::Key,
            keys: vec!["Enter".to_owned()],
            modifiers: Default::default(),
            key_count: 1,
            extra: Default::default(),
        }
    }

    fn layout<'a>(
        style: &ResolvedKeystrokeStyle,
        chips: &'a [KeystrokeChip],
    ) -> Vec<KeystrokeChipLayout<'a>> {
        let measure = |text: &str| text.chars().count() as f64 * style.size * 0.62;
        let options = KeystrokeLayoutOptions::new(1920.0, 1080.0, &measure);
        layout_keystroke_chips(chips, style, &options)
    }

    #[test]
    fn margin_defaults_scales_and_moves_edge_anchors() {
        // No overlay style: the 32px keystroke default at 1080p.
        let fallback = resolve_keystroke_style(None, 1920.0);
        assert_eq!(fallback.margin, 32.0);
        assert_eq!(resolve_keystroke_style(None, 960.0).margin, 16.0);

        let style_with = |position: KeystrokePosition, margin: Option<f64>| {
            resolve_keystroke_style(
                Some(&KeystrokeOverlayStyle {
                    enabled: true,
                    position,
                    size: 30.0,
                    opacity: 0.92,
                    margin,
                }),
                1920.0,
            )
        };

        // Bottom-left: both axes sit `margin` inside their edges.
        let chips = [chip("a", 0.0)];
        let near = layout(
            &style_with(KeystrokePosition::BottomLeft, Some(0.0)),
            &chips,
        );
        assert_eq!(near[0].x, 0.0);
        assert!((near[0].y + near[0].height - 1080.0).abs() < 1e-9);
        let far = layout(
            &style_with(KeystrokePosition::BottomLeft, Some(200.0)),
            &chips,
        );
        assert_eq!(far[0].x, 200.0);
        assert!((far[0].y + far[0].height - 880.0).abs() < 1e-9);

        // Top-right mirrors both axes.
        let corner = layout(&style_with(KeystrokePosition::TopRight, Some(50.0)), &chips);
        assert!((corner[0].x + corner[0].width - 1870.0).abs() < 1e-9);
        assert_eq!(corner[0].y, 50.0);

        // Centre never moves with the margin.
        let centre_a = layout(
            &style_with(KeystrokePosition::MiddleCenter, Some(0.0)),
            &chips,
        );
        let centre_b = layout(
            &style_with(KeystrokePosition::MiddleCenter, Some(200.0)),
            &chips,
        );
        assert_eq!(centre_a[0].x, centre_b[0].x);
        assert_eq!(centre_a[0].y, centre_b[0].y);

        // Out-of-range authored margins clamp on resolve.
        assert_eq!(
            style_with(KeystrokePosition::BottomLeft, Some(999.0)).margin,
            200.0
        );
    }

    #[test]
    fn current_os_is_one_of_the_three() {
        assert!(matches!(
            KeyLabelOs::current(),
            KeyLabelOs::MacOs | KeyLabelOs::Linux | KeyLabelOs::Windows
        ));
    }
}
