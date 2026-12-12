//! Caption style resolution and block layout.
//!
//! The layout is pure: all text measurement goes through a caller-supplied callback, so the
//! preview and the exporter rasterise exactly the same lines and blocks.

use ezdit_model::{Caption, CaptionFont, CaptionPosition, CaptionWord};
use serde::Serialize;

/// Captions are authored against a 1080p reference frame.
pub const CAPTION_REFERENCE_WIDTH: f64 = 1920.0;

/// Default font size used when a caption has no style.
pub const DEFAULT_CAPTION_SIZE: f64 = 42.0;

/// Sans-serif stack shared by the burned-in caption pass.
pub const CAPTION_FONT_SANS: &str =
    "\"Geist\", ui-sans-serif, system-ui, -apple-system, \"Segoe UI\", sans-serif";
/// Serif stack shared by the burned-in caption pass.
pub const CAPTION_FONT_SERIF: &str = "ui-serif, Georgia, Cambria, \"Times New Roman\", serif";
/// Monospace stack shared by the burned-in caption pass.
pub const CAPTION_FONT_MONO: &str =
    "\"Geist Mono\", ui-monospace, \"SF Mono\", SFMono-Regular, Menlo, monospace";

/// Resolved caption typography for a concrete canvas.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedCaptionStyle {
    pub font: CaptionFont,
    pub size: f64,
    pub position: CaptionPosition,
    pub highlight_word: bool,
    pub font_family: &'static str,
    pub font_weight: u32,
    /// Inactive-word colour override (`None` = theme).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_color: Option<[f32; 4]>,
    /// Text outline colour override (`None` = no stroke).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<[f32; 4]>,
    /// Resolved text outline width in layout pixels.
    #[serde(skip_serializing_if = "is_zero")]
    pub outline_width: f64,
    /// Plate colour override (`None` = theme plate).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_color: Option<[f32; 4]>,
    /// Resolved plate opacity (`None` = theme plate alpha).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_opacity: Option<f64>,
    /// Resolved plate corner radius in layout pixels (`None` = size-derived).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_radius: Option<f64>,
    /// Karaoke active-word colour override (`None` = theme).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_color: Option<[f32; 4]>,
    /// Resolved space-from-border in layout pixels for edge anchors
    /// (authored margin scaled to this canvas; centre anchors ignore it).
    pub margin: f64,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl Default for ResolvedCaptionStyle {
    fn default() -> Self {
        Self {
            font: CaptionFont::Sans,
            size: DEFAULT_CAPTION_SIZE,
            position: CaptionPosition::Bottom,
            highlight_word: true,
            font_family: CAPTION_FONT_SANS,
            font_weight: 600,
            text_color: None,
            outline_color: None,
            outline_width: 0.0,
            background_color: None,
            background_opacity: None,
            background_radius: None,
            highlight_color: None,
            margin: ezdit_model::DEFAULT_CAPTION_MARGIN,
        }
    }
}

/// Parses a CSS hex colour (`#rgb`, `#rrggbb`, `#rrggbbaa`) into straight
/// `0..=1` RGBA. Returns `None` for anything else (callers fall back to theme).
fn parse_hex_color(value: &str) -> Option<[f32; 4]> {
    let hex = value.trim().strip_prefix('#')?;
    let expanded: String = match hex.len() {
        3 | 4 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 | 8 => hex.to_owned(),
        _ => return None,
    };
    let channel = |index: usize| -> Option<f32> {
        u8::from_str_radix(expanded.get(index * 2..index * 2 + 2)?, 16)
            .ok()
            .map(|byte| f32::from(byte) / 255.0)
    };
    let alpha = if expanded.len() >= 8 {
        channel(3)?
    } else {
        1.0
    };
    Some([channel(0)?, channel(1)?, channel(2)?, alpha])
}

/// Returns the font stack for a caption font token.
#[must_use]
pub fn caption_font_stack(font: CaptionFont) -> &'static str {
    match font {
        CaptionFont::Sans => CAPTION_FONT_SANS,
        CaptionFont::Serif => CAPTION_FONT_SERIF,
        CaptionFont::Mono => CAPTION_FONT_MONO,
    }
}

fn caption_font_weight(font: CaptionFont) -> u32 {
    match font {
        CaptionFont::Sans => 600,
        CaptionFont::Serif => 500,
        CaptionFont::Mono => 600,
    }
}

/// Resolves a caption's optional style into concrete layout values.
///
/// `reference_width` is the project canvas width and `scale` the caller's caption scale
/// multiplier.
#[must_use]
pub fn resolve_caption_style(
    caption: &Caption,
    reference_width: f64,
    scale: f64,
) -> ResolvedCaptionStyle {
    let base = caption.style.clone().unwrap_or(ezdit_model::CaptionStyle {
        size: DEFAULT_CAPTION_SIZE,
        ..ezdit_model::CaptionStyle::default()
    });
    let width_scale = reference_width.max(0.01) / CAPTION_REFERENCE_WIDTH;
    let user_scale = crate::math::clamp(scale, 0.1, 4.0);
    // A preview drag sets a per-caption placement whose scale rides on the styled size.
    let placement_scale = caption.placement().map_or(1.0, |placement| placement.scale);
    let size =
        crate::math::clamp(base.size, 8.0, 400.0) * width_scale * user_scale * placement_scale;
    let px_scale = width_scale * user_scale * placement_scale;
    ResolvedCaptionStyle {
        font: base.font,
        size: size.max(6.0),
        position: base.position,
        highlight_word: base.highlight_word,
        font_family: caption_font_stack(base.font),
        font_weight: base
            .font_weight
            .filter(|weight| (100..=900).contains(weight))
            .unwrap_or_else(|| caption_font_weight(base.font)),
        text_color: base.text_color.as_deref().and_then(parse_hex_color),
        outline_color: base.outline_color.as_deref().and_then(parse_hex_color),
        outline_width: base
            .outline_width
            .filter(|width| width.is_finite())
            .map_or(0.0, |width| width.clamp(0.0, 64.0) * px_scale),
        background_color: base.background_color.as_deref().and_then(parse_hex_color),
        background_opacity: base
            .background_opacity
            .filter(|opacity| opacity.is_finite())
            .map(|opacity| opacity.clamp(0.0, 1.0)),
        background_radius: base
            .background_radius
            .filter(|radius| radius.is_finite())
            .map(|radius| radius.clamp(0.0, 4096.0) * px_scale),
        highlight_color: base.highlight_color.as_deref().and_then(parse_hex_color),
        // Space-from-border is placement, not type size: it scales with the
        // canvas width only (never the caption scale multiplier).
        margin: base.margin_value() * width_scale,
    }
}

/// CSS/Canvas font shorthand for a resolved caption style.
#[must_use]
pub fn caption_font(style: &ResolvedCaptionStyle) -> String {
    format!(
        "{} {}px {}",
        style.font_weight, style.size, style.font_family
    )
}

/// A measured token inside a caption line.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionToken {
    pub text: String,
    pub start: f64,
    pub end: f64,
    /// Index into `caption.words`, or `-1` for generated punctuation/ellipsis.
    pub word_index: i32,
    pub x: f64,
    pub width: f64,
}

/// One wrapped caption line.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionLine {
    pub tokens: Vec<CaptionToken>,
    pub width: f64,
}

/// A laid-out caption block, including the plate padding.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionBlock {
    pub caption: Caption,
    pub style: ResolvedCaptionStyle,
    pub lines: Vec<CaptionLine>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub padding_x: f64,
    pub padding_y: f64,
    pub line_height: f64,
    pub radius: f64,
}

/// Caller-supplied text measurement in layout pixels.
pub type CaptionMeasure<'a> = dyn Fn(&str, &ResolvedCaptionStyle) -> f64 + 'a;

/// Options for [`layout_caption_blocks`].
#[allow(missing_docs)]
#[derive(Clone, Copy)]
pub struct CaptionLayoutOptions<'a> {
    pub canvas_width: f64,
    pub canvas_height: f64,
    pub scale: f64,
    pub max_width_ratio: f64,
    pub safe_margin_x: f64,
    pub safe_margin_y: f64,
    pub max_lines: usize,
    pub measure_text: &'a CaptionMeasure<'a>,
}

impl<'a> CaptionLayoutOptions<'a> {
    /// Creates options with the reference defaults and a measurement callback.
    #[must_use]
    pub fn new(
        canvas_width: f64,
        canvas_height: f64,
        measure_text: &'a CaptionMeasure<'a>,
    ) -> Self {
        Self {
            canvas_width,
            canvas_height,
            scale: 1.0,
            max_width_ratio: 0.8,
            safe_margin_x: 0.06,
            safe_margin_y: 0.08,
            max_lines: 3,
            measure_text,
        }
    }
}

/// Captions visible at `time` (`start <= t < end`), in project order.
#[must_use]
pub fn captions_at(captions: &[Caption], time: f64) -> Vec<&Caption> {
    captions
        .iter()
        .filter(|caption| time >= caption.start && time < caption.end)
        .collect()
}

/// First active caption, for callers that only need one.
#[must_use]
pub fn caption_at(captions: &[Caption], time: f64) -> Option<&Caption> {
    captions
        .iter()
        .find(|caption| time >= caption.start && time < caption.end)
}

/// Index of the word being spoken at `time`, or `-1` between words.
#[must_use]
pub fn active_word_index(caption: &Caption, time: f64) -> i32 {
    for (index, word) in caption.words.iter().enumerate() {
        if time >= word.start && time < word.end {
            return index as i32;
        }
    }
    -1
}

/// Index of the word to paint in the karaoke highlight colour at `time`.
///
/// Returns `-1` when `highlight_word` is off, so a caption with the toggle
/// disabled never paints an active word — in preview or export.
#[must_use]
pub fn highlighted_word_index(caption: &Caption, time: f64, highlight_word: bool) -> i32 {
    if highlight_word {
        active_word_index(caption, time)
    } else {
        -1
    }
}

/// Entrance/exit alpha for one caption.
///
/// Only this scalar animates with the playhead, so the caption texture stays cached across the
/// fade.
#[must_use]
pub fn caption_fade_alpha(caption: &Caption, time: f64, fade: f64) -> f64 {
    if time < caption.start || time >= caption.end {
        return 0.0;
    }
    let duration = (caption.end - caption.start).max(0.0);
    if duration <= 0.0 {
        return 0.0;
    }
    let ramp = fade.clamp(0.0, duration * 0.5);
    if ramp <= 0.0001 {
        return 1.0;
    }
    let fade_in = crate::math::smoothstep(caption.start, caption.start + ramp, time);
    let fade_out = 1.0 - crate::math::smoothstep(caption.end - ramp, caption.end, time);
    crate::math::clamp(fade_in.min(fade_out), 0.0, 1.0)
}

/// Combined opacity for overlapping captions (the most transparent wins).
#[must_use]
pub fn captions_opacity_at(captions: &[Caption], time: f64, fade: f64) -> f64 {
    let mut opacity: f64 = 1.0;
    for caption in captions {
        opacity = opacity.min(caption_fade_alpha(caption, time, fade));
    }
    opacity
}

fn fallback_text(caption: &Caption) -> String {
    if !caption.text.trim().is_empty() {
        return caption.text.clone();
    }
    caption
        .words
        .iter()
        .map(|word| word.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

struct RawToken {
    text: String,
    start: f64,
    end: f64,
    word_index: i32,
}

fn paragraph_tokens(caption: &Caption) -> Vec<Vec<RawToken>> {
    let text = fallback_text(caption);
    let mut word_cursor = 0usize;
    let mut paragraphs = Vec::new();
    for paragraph in text.split('\n') {
        let paragraph = paragraph.strip_suffix('\r').unwrap_or(paragraph);
        let mut tokens = Vec::new();
        for word in paragraph.split_whitespace() {
            let entry: Option<&CaptionWord> = caption.words.get(word_cursor);
            tokens.push(RawToken {
                text: word.to_owned(),
                start: entry.map_or(caption.start, |word| word.start),
                end: entry.map_or(caption.end, |word| word.end),
                word_index: if entry.is_some() {
                    word_cursor as i32
                } else {
                    -1
                },
            });
            if entry.is_some() {
                word_cursor += 1;
            }
        }
        if !tokens.is_empty() {
            paragraphs.push(tokens);
        }
    }
    paragraphs
}

fn append_token(line: &mut CaptionLine, token: &RawToken, x: f64, width: f64) {
    line.tokens.push(CaptionToken {
        text: token.text.clone(),
        start: token.start,
        end: token.end,
        word_index: token.word_index,
        x,
        width,
    });
    line.width = x + width;
}

fn append_ellipsis(
    line: &mut CaptionLine,
    style: &ResolvedCaptionStyle,
    measure: &CaptionMeasure<'_>,
) {
    let text = "…";
    let width = measure(text, style);
    let space = if line.tokens.is_empty() {
        0.0
    } else {
        measure(" ", style)
    };
    let x = line.width + space;
    let end = line.tokens.last().map_or(0.0, |token| token.end);
    line.tokens.push(CaptionToken {
        text: text.to_owned(),
        start: end,
        end,
        word_index: -1,
        x,
        width,
    });
    line.width = x + width;
}

/// Wraps one caption into at most `max_lines` measured lines.
///
/// Word timings are preserved so the pass can paint the active word (karaoke) without re-laying
/// out the block.
#[must_use]
pub fn layout_caption_lines(
    caption: &Caption,
    style: &ResolvedCaptionStyle,
    max_width: f64,
    measure_text: &CaptionMeasure<'_>,
    max_lines: usize,
) -> Vec<CaptionLine> {
    let limit = max_lines.max(1);
    let width_limit = max_width.max(1.0);
    let space_width = measure_text(" ", style);
    let mut lines: Vec<CaptionLine> = Vec::new();
    let mut line = CaptionLine::default();

    for paragraph in paragraph_tokens(caption) {
        for token in &paragraph {
            let width = measure_text(&token.text, style);
            let gap = if line.tokens.is_empty() {
                0.0
            } else {
                space_width
            };
            if !line.tokens.is_empty() && line.width + gap + width > width_limit {
                lines.push(std::mem::take(&mut line));
            }
            let x = if line.tokens.is_empty() {
                0.0
            } else {
                line.width + space_width
            };
            append_token(&mut line, token, x, width);
        }
        if !line.tokens.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
    }
    if !line.tokens.is_empty() {
        lines.push(line);
    }
    if lines.is_empty() {
        return lines;
    }

    if lines.len() > limit {
        lines.truncate(limit);
        if let Some(last) = lines.last_mut() {
            append_ellipsis(last, style, measure_text);
        }
        return lines;
    }
    lines
}

fn block_width(lines: &[CaptionLine], style: &ResolvedCaptionStyle, max_width: f64) -> f64 {
    let content = lines.iter().fold(0.0f64, |acc, line| acc.max(line.width));
    max_width.min(content + style.size * 1.1)
}

/// Lays out every active caption into non-overlapping blocks.
///
/// Captions sharing an anchor (`top`, `middle`, `bottom`) stack in start order; the latest caption
/// never covers an earlier one. Edge-anchored stacks sit their `margin`
/// (space-from-border) inside the anchored canvas edge(s); centre-anchored
/// blocks stay centred. Dragged (placement-override) captions sit exactly
/// where they were dropped, clamped inside the safe margins.
#[must_use]
pub fn layout_caption_blocks(
    captions: &[Caption],
    options: &CaptionLayoutOptions<'_>,
) -> Vec<CaptionBlock> {
    let canvas_width = options.canvas_width.max(1.0);
    let canvas_height = options.canvas_height.max(1.0);
    let safe_x = options.safe_margin_x.clamp(0.0, 0.45) * canvas_width;
    let safe_y = options.safe_margin_y.clamp(0.0, 0.45) * canvas_height;
    let ratio = options.max_width_ratio.clamp(0.1, 1.0);
    let max_width = (canvas_width * ratio)
        .min(canvas_width - safe_x * 2.0)
        .max(1.0);
    let max_lines = options.max_lines.max(1);
    let measure = options.measure_text;
    let mut blocks: Vec<CaptionBlock> = Vec::new();

    for caption in captions {
        let style = resolve_caption_style(caption, canvas_width, options.scale);
        let padding_x = style.size * 0.55;
        let padding_y = style.size * 0.28;
        let line_height = style.size * 1.32;
        let lines = layout_caption_lines(
            caption,
            &style,
            max_width - padding_x * 2.0,
            measure,
            max_lines,
        );
        if lines.is_empty() {
            continue;
        }
        let width = block_width(&lines, &style, max_width);
        let height = lines.len() as f64 * line_height + padding_y * 2.0;
        blocks.push(CaptionBlock {
            caption: caption.clone(),
            style,
            lines,
            x: 0.0,
            y: 0.0,
            width,
            height,
            padding_x,
            padding_y,
            line_height,
            radius: style
                .background_radius
                .unwrap_or_else(|| (style.size * 0.55).min(height * 0.4)),
        });
    }

    // Captions with a preview-drag placement sit exactly where they were dropped and
    // take no part in the anchor stacks below.
    for block in &mut blocks {
        if let Some(placement) = block.caption.placement() {
            let centre_x = placement.x * canvas_width;
            let centre_y = placement.y * canvas_height;
            let min_x = safe_x.min((canvas_width - block.width).max(0.0));
            let max_x = (canvas_width - safe_x - block.width).max(min_x);
            let min_y = safe_y.min((canvas_height - block.height).max(0.0));
            let max_y = (canvas_height - safe_y - block.height).max(min_y);
            block.x = (centre_x - block.width / 2.0).clamp(min_x, max_x);
            block.y = (centre_y - block.height / 2.0).clamp(min_y, max_y);
        }
    }

    // Anchor stacks group by the grid row; each block's column comes from its own cell
    // (legacy `Top`/`Middle`/`Bottom` are the centred column).
    let mut rows: [Vec<usize>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (index, block) in blocks.iter().enumerate() {
        if block.caption.placement().is_some() {
            continue;
        }
        let row = (block.style.position.align_y() * 2.0).round() as usize;
        rows[row.min(2)].push(index);
    }

    for (row, indices) in rows.iter_mut().enumerate() {
        if indices.is_empty() {
            continue;
        }
        indices.sort_by(|a, b| {
            let left = &blocks[*a];
            let right = &blocks[*b];
            left.caption
                .start
                .total_cmp(&right.caption.start)
                .then(left.caption.end.total_cmp(&right.caption.end))
        });
        let gap = (canvas_height * 0.012).max(0.0);
        let total: f64 = indices
            .iter()
            .map(|index| blocks[*index].height)
            .sum::<f64>()
            + gap * (indices.len().saturating_sub(1)) as f64;

        // Space-from-border: the stack edge nearest the anchored border sits
        // `margin` inside it (top row: first block; bottom row: last block).
        // The middle row stays centred whatever the margin.
        let edge_inset_y = match row {
            0 => blocks[indices[0]].style.margin,
            2 => indices
                .last()
                .map_or(0.0, |&index| blocks[index].style.margin),
            _ => 0.0,
        }
        .clamp(0.0, canvas_height);

        let mut y = match row {
            0 => edge_inset_y,
            1 => ((canvas_height - total) / 2.0).max(0.0),
            _ => (canvas_height - edge_inset_y - total).max(0.0),
        };

        for index in indices.iter() {
            let block = &mut blocks[*index];
            let inset_x = block.style.margin.clamp(0.0, canvas_width);
            let max_x = (canvas_width - block.width).max(0.0);
            block.x = match block.style.position.align_x() {
                x if x < 0.25 => inset_x,
                x if x > 0.75 => canvas_width - inset_x - block.width,
                _ => (canvas_width - block.width) / 2.0,
            }
            .max(0.0)
            .min(max_x);
            block.y = y;
            y += block.height + gap;
        }
    }

    blocks
}

/// Font shorthand for a block, used by the Canvas2D rasteriser.
#[must_use]
pub fn caption_block_font(block: &CaptionBlock) -> String {
    caption_font(&block.style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_model::{CaptionId, CaptionStyle, CaptionWord, Extra};

    fn caption(style: Option<CaptionStyle>) -> Caption {
        Caption {
            id: CaptionId::from("cap-1"),
            start: 0.0,
            end: 2.0,
            text: "one two".to_owned(),
            words: vec![
                CaptionWord {
                    text: "one".to_owned(),
                    start: 0.0,
                    end: 1.0,
                },
                CaptionWord {
                    text: "two".to_owned(),
                    start: 1.0,
                    end: 2.0,
                },
            ],
            style,
            extra: Extra::new(),
        }
    }

    #[test]
    fn highlight_word_defaults_on_and_the_toggle_gates_the_active_word() {
        assert!(
            ResolvedCaptionStyle::default().highlight_word,
            "the resolved default highlights"
        );
        let unstyled = caption(None);
        let resolved = resolve_caption_style(&unstyled, 1920.0, 1.0);
        assert!(resolved.highlight_word, "no style means highlight on");
        assert_eq!(
            highlighted_word_index(&unstyled, 0.5, resolved.highlight_word),
            0,
            "karaoke active word at 0.5 s"
        );

        let off = CaptionStyle {
            highlight_word: false,
            ..CaptionStyle::default()
        };
        let styled_off = caption(Some(off));
        let resolved_off = resolve_caption_style(&styled_off, 1920.0, 1.0);
        assert!(!resolved_off.highlight_word);
        assert_eq!(
            highlighted_word_index(&styled_off, 0.5, resolved_off.highlight_word),
            -1,
            "toggle off: no word is highlighted even mid-word"
        );
        assert_eq!(
            highlighted_word_index(&styled_off, 1.5, resolved_off.highlight_word),
            -1
        );

        let on = CaptionStyle {
            highlight_word: true,
            ..CaptionStyle::default()
        };
        let styled_on = caption(Some(on));
        let resolved_on = resolve_caption_style(&styled_on, 1920.0, 1.0);
        assert_eq!(
            highlighted_word_index(&styled_on, 1.5, resolved_on.highlight_word),
            1,
            "toggle back on: karaoke highlighting resumes"
        );
    }

    fn layout_one(caption: &Caption) -> CaptionBlock {
        let measure = |text: &str, style: &ResolvedCaptionStyle| {
            text.chars().count() as f64 * style.size * 0.5
        };
        let options = CaptionLayoutOptions::new(1920.0, 1080.0, &measure);
        layout_caption_blocks(std::slice::from_ref(caption), &options)
            .into_iter()
            .next()
            .expect("one block")
    }

    fn with_margin(position: CaptionPosition, margin: Option<f64>) -> Caption {
        caption(Some(CaptionStyle {
            position,
            margin,
            ..CaptionStyle::default()
        }))
    }

    #[test]
    fn margin_defaults_and_scales_with_canvas_width() {
        let unstyled = caption(None);
        assert_eq!(
            resolve_caption_style(&unstyled, 1920.0, 1.0).margin,
            48.0,
            "no authored margin resolves to the 48px default at 1080p"
        );
        assert_eq!(resolve_caption_style(&unstyled, 960.0, 1.0).margin, 24.0);
        let authored = with_margin(CaptionPosition::Bottom, Some(200.0));
        assert_eq!(
            resolve_caption_style(&authored, 1920.0, 2.0).margin,
            200.0,
            "margin scales with canvas width, not the caption size scale"
        );
        let wild = with_margin(CaptionPosition::Bottom, Some(999.0));
        assert_eq!(resolve_caption_style(&wild, 1920.0, 1.0).margin, 200.0);
    }

    #[test]
    fn margin_moves_edge_anchors_and_leaves_centre_alone() {
        // Bottom-centre: raising the margin lifts the block off the bottom edge.
        let close = layout_one(&with_margin(CaptionPosition::Bottom, Some(0.0)));
        let far = layout_one(&with_margin(CaptionPosition::Bottom, Some(200.0)));
        assert!(
            (close.y + close.height - 1080.0).abs() < 1e-9,
            "touching the edge"
        );
        assert!(
            (far.y + far.height - 880.0).abs() < 1e-9,
            "200px from the edge"
        );
        assert_eq!(close.x, far.x, "still horizontally centred");

        // Top-left corner: both insets follow the margin.
        let corner = layout_one(&with_margin(CaptionPosition::TopLeft, Some(150.0)));
        assert_eq!(corner.x, 150.0);
        assert_eq!(corner.y, 150.0);

        // Bottom-right: the far corner keeps the margin on both axes.
        let corner = layout_one(&with_margin(CaptionPosition::BottomRight, Some(60.0)));
        assert!((corner.x + corner.width - 1860.0).abs() < 1e-9);
        assert!((corner.y + corner.height - 1020.0).abs() < 1e-9);

        // Middle-left: margin moves it horizontally only; vertically centred.
        let middle_left = layout_one(&with_margin(CaptionPosition::MiddleLeft, Some(90.0)));
        assert_eq!(middle_left.x, 90.0);
        assert!((middle_left.y + middle_left.height / 2.0 - 540.0).abs() < 1e-9);

        // True centre: identical placement whatever the margin.
        let centre_small = layout_one(&with_margin(CaptionPosition::Middle, Some(0.0)));
        let centre_large = layout_one(&with_margin(CaptionPosition::Middle, Some(200.0)));
        assert_eq!(centre_small.x, centre_large.x);
        assert_eq!(centre_small.y, centre_large.y);
        assert!((centre_small.x + centre_small.width / 2.0 - 960.0).abs() < 1e-9);
        assert!((centre_small.y + centre_small.height / 2.0 - 540.0).abs() < 1e-9);
    }
}
