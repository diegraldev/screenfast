//! Pure inspector logic ported from the PWA.
//!
//! Everything here is framework-free so the rules the panel enforces — caption retiming, mask
//! morphs, zoom-segment defaults and background presets — are unit-testable without a window.
//! The reference implementations live in `src/editor/inspector/*.ts`.

use ezdit_core::KeyModifiers;
use ezdit_model::{
    BlurBlock, BlurBlockId, BlurFollowMode, Caption, CaptionFont, CaptionPosition, CaptionStyle,
    CaptionWord, Easing, Extra, GradientPreset, KeystrokeChip, KeystrokeId, KeystrokeKind,
    KeystrokeOverlayStyle, MaskKeyframe, MaskShape, MaskStyle, ZoomEase, ZoomFocus, ZoomId,
    ZoomSegment, ZoomSpotlight,
};

/// Factory corner radius for a layer, in project pixels.
pub const DEFAULT_LAYER_RADIUS: f64 = 18.0;
/// Factory border colour for a webcam mask.
pub const DEFAULT_MASK_BORDER: &str = "#ffffff";
/// Shortest caption block we allow while retiming, in seconds.
pub const MIN_CAPTION_DURATION: f64 = 0.1;
/// Longer captions are almost always a typo in a scrubbed value.
pub const MAX_CAPTION_DURATION: f64 = 120.0;
/// Lowest zoom factor a segment may hold.
pub const ZOOM_MIN: f64 = 1.0;
/// Highest zoom factor a segment may hold.
pub const ZOOM_MAX: f64 = 5.0;
/// Default zoom factor when creating a segment.
pub const ZOOM_DEFAULT_SCALE: f64 = 1.25;
/// Default lead-in ramp before a zoom segment reaches full scale, in seconds.
pub const ZOOM_DEFAULT_LEAD_IN: f64 = 1.0;
/// Default tail ramp when a zoom segment exits, in seconds.
pub const ZOOM_DEFAULT_TAIL: f64 = 1.0;
/// Default segment length when created at the playhead, in seconds.
pub const ZOOM_DEFAULT_DURATION: f64 = 2.5;
/// Default duration for a manually added caption, in seconds.
pub const DEFAULT_CAPTION_DURATION: f64 = 2.0;
/// Default morph length between two camera shapes, in seconds.
pub const DEFAULT_MASK_TRANSITION: f64 = 0.4;
/// Shortest morph allowed, in seconds.
pub const MIN_MASK_TRANSITION: f64 = 0.1;
/// Longest morph allowed, in seconds.
pub const MAX_MASK_TRANSITION: f64 = 2.0;
/// Caption type size used when a caption has no explicit style.
pub const DEFAULT_CAPTION_SIZE: f64 = 42.0;

/// Two keyframes closer than this are treated as the same edit.
const SAME_TIME: f64 = 0.02;
const EPSILON: f64 = 1e-6;

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

fn finite(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

/// The zoom spotlight defaults shared by the segment editor and new segments.
#[must_use]
pub fn default_spotlight() -> ZoomSpotlight {
    ZoomSpotlight {
        enabled: false,
        dim: 0.5,
        radius: 0.32,
        feather: 0.2,
    }
}

/// The keystroke overlay defaults applied when the project has no style yet.
#[must_use]
pub fn default_keystroke_style() -> KeystrokeOverlayStyle {
    KeystrokeOverlayStyle::default()
}

/// Caption typography resolved against the panel defaults.
#[must_use]
pub fn resolve_caption_style(caption: &Caption) -> CaptionStyle {
    let mut style = CaptionStyle {
        font: CaptionFont::Sans,
        size: DEFAULT_CAPTION_SIZE,
        position: CaptionPosition::Bottom,
        highlight_word: true,
        ..CaptionStyle::default()
    };
    if let Some(custom) = &caption.style {
        style.font = custom.font;
        style.size = custom.size;
        style.position = custom.position;
        style.highlight_word = custom.highlight_word;
        style.text_color = custom.text_color.clone();
        style.outline_color = custom.outline_color.clone();
        style.outline_width = custom.outline_width;
        style.background_color = custom.background_color.clone();
        style.background_opacity = custom.background_opacity;
        style.background_radius = custom.background_radius;
        style.highlight_color = custom.highlight_color.clone();
        style.font_weight = custom.font_weight;
    }
    style
}

/// Applies a caption preset to a caption, preserving its position so picking a
/// look never moves the caption on screen.
#[must_use]
pub fn apply_caption_preset(
    caption: &Caption,
    preset: &ezdit_model::CaptionPreset,
) -> CaptionStyle {
    let position = resolve_caption_style(caption).position;
    preset.style(position)
}

/// Spreads words evenly across a degenerate source range.
fn spread_words(words: &[CaptionWord], start: f64, end: f64) -> Vec<CaptionWord> {
    let span = end - start;
    let slice = span / words.len() as f64;
    words
        .iter()
        .enumerate()
        .map(|(index, word)| CaptionWord {
            text: word.text.clone(),
            start: start + slice * index as f64,
            end: start + slice * (index + 1) as f64,
        })
        .collect()
}

fn scale_words(words: &[CaptionWord], from: (f64, f64), to: (f64, f64)) -> Vec<CaptionWord> {
    if words.is_empty() {
        return Vec::new();
    }
    let from_span = from.1 - from.0;
    let to_span = to.1 - to.0;
    if from_span <= EPSILON {
        return spread_words(words, to.0, to.1);
    }
    let ratio = to_span / from_span;
    let mut cursor = to.0;
    words
        .iter()
        .map(|word| {
            let start = clamp(to.0 + (word.start - from.0) * ratio, cursor, to.1);
            let end = clamp(to.0 + (word.end - from.0) * ratio, start, to.1);
            cursor = end;
            CaptionWord {
                text: word.text.clone(),
                start,
                end,
            }
        })
        .collect()
}

/// Creates an editable caption block at `start` with default 2.0 s duration.
#[must_use]
pub fn create_caption(start: f64) -> Caption {
    let start = ((finite(start, 0.0) * 100.0).round() / 100.0).max(0.0);
    Caption {
        id: ezdit_model::CaptionId::from(ezdit_model::fresh_id().as_str()),
        start,
        end: start + DEFAULT_CAPTION_DURATION,
        text: "New caption".to_owned(),
        words: Vec::new(),
        style: None,
        extra: Extra::new(),
    }
}

/// Updates a caption's text and keeps word timings aligned with the new words.
#[must_use]
pub fn retext_caption(caption: &Caption, text: &str) -> Caption {
    if caption.text == text {
        return caption.clone();
    }
    let mut next = caption.clone();
    next.text = text.to_owned();
    if !caption.words.is_empty() {
        let tokens: Vec<&str> = text.split_whitespace().collect();
        if tokens.is_empty() {
            next.words = Vec::new();
        } else {
            let span = (caption.end - caption.start).max(MIN_CAPTION_DURATION);
            let slice = span / tokens.len() as f64;
            next.words = tokens
                .into_iter()
                .enumerate()
                .map(|(index, word)| CaptionWord {
                    text: word.to_owned(),
                    start: caption.start + slice * index as f64,
                    end: caption.start + slice * (index + 1) as f64,
                })
                .collect();
        }
    }
    next
}

/// Moves and resizes a caption block, keeping word timings proportional to the block.
#[must_use]
pub fn retime_caption(caption: &Caption, start: f64, end: f64) -> Caption {
    let next_start = finite(start, caption.start).max(0.0);
    let requested = finite(end, caption.end);
    let next_end = clamp(
        (next_start + MIN_CAPTION_DURATION).max(requested),
        next_start + MIN_CAPTION_DURATION,
        next_start + MAX_CAPTION_DURATION,
    );
    if (next_start - caption.start).abs() < EPSILON && (next_end - caption.end).abs() < EPSILON {
        return caption.clone();
    }
    let mut next = caption.clone();
    next.start = next_start;
    next.end = next_end;
    next.words = scale_words(
        &caption.words,
        (caption.start, caption.end),
        (next_start, next_end),
    );
    next
}

/// Mask keyframes in playback order. Never returns the live array.
#[must_use]
pub fn mask_transitions(mask: Option<&MaskStyle>) -> Vec<MaskKeyframe> {
    let mut frames = mask
        .and_then(|mask| mask.keyframes.clone())
        .unwrap_or_default();
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    frames
}

/// The shape visible at a timeline time, mirroring the renderer.
#[must_use]
pub fn mask_shape_at(mask: Option<&MaskStyle>, time: f64) -> MaskShape {
    let Some(mask) = mask else {
        return MaskShape::Rounded;
    };
    let mut shape = mask.shape;
    for frame in mask_transitions(Some(mask)) {
        if time < frame.time {
            return shape;
        }
        shape = frame.shape;
    }
    shape
}

/// Adds (or replaces) a morph at `time`. The base shape is left untouched.
#[must_use]
pub fn add_mask_transition(
    mask: Option<&MaskStyle>,
    time: f64,
    shape: MaskShape,
    duration: f64,
) -> MaskStyle {
    let at = (finite(time, 0.0) * 100.0).round().max(0.0) / 100.0;
    let span = clamp(
        finite(duration, DEFAULT_MASK_TRANSITION),
        MIN_MASK_TRANSITION,
        MAX_MASK_TRANSITION,
    );
    let mut frames: Vec<MaskKeyframe> = mask_transitions(mask)
        .into_iter()
        .filter(|frame| (frame.time - at).abs() > SAME_TIME)
        .collect();
    frames.push(MaskKeyframe {
        time: at,
        shape,
        duration: Some(span),
        easing: Some(Easing::EaseInOut),
    });
    frames.sort_by(|a, b| a.time.total_cmp(&b.time));
    let mut next = mask.cloned().unwrap_or(MaskStyle {
        shape,
        ..MaskStyle::default()
    });
    if mask.is_none() {
        next.shape = shape;
    }
    next.keyframes = Some(frames);
    next
}

/// Picks a shape. With animation off the shape becomes the base and morphs are dropped.
#[must_use]
pub fn with_mask_shape(
    mask: Option<&MaskStyle>,
    shape: MaskShape,
    time: f64,
    animate: bool,
    duration: f64,
) -> MaskStyle {
    if !animate {
        let mut base = mask.cloned().unwrap_or(MaskStyle::default());
        base.shape = shape;
        base.keyframes = None;
        return base;
    }
    add_mask_transition(mask, time, shape, duration)
}

/// Applies one morph length to every transition on the layer.
#[must_use]
pub fn set_mask_transition_duration(mask: Option<&MaskStyle>, duration: f64) -> MaskStyle {
    let span = clamp(
        finite(duration, DEFAULT_MASK_TRANSITION),
        MIN_MASK_TRANSITION,
        MAX_MASK_TRANSITION,
    );
    let mut next = mask.cloned().unwrap_or(MaskStyle {
        shape: MaskShape::Rounded,
        ..MaskStyle::default()
    });
    next.keyframes = Some(
        mask_transitions(mask)
            .into_iter()
            .map(|frame| MaskKeyframe {
                duration: Some(span),
                ..frame
            })
            .collect(),
    );
    next
}

/// The duration shown in the UI: the last morph, or the default.
#[must_use]
pub fn mask_transition_duration(mask: Option<&MaskStyle>) -> f64 {
    mask_transitions(mask)
        .last()
        .and_then(|frame| frame.duration)
        .unwrap_or(DEFAULT_MASK_TRANSITION)
}

/// Deletes the morph at `time`, keeping the other transitions.
#[must_use]
pub fn remove_mask_transition(mask: Option<&MaskStyle>, time: f64) -> MaskStyle {
    let frames: Vec<MaskKeyframe> = mask_transitions(mask)
        .into_iter()
        .filter(|frame| (frame.time - time).abs() > SAME_TIME)
        .collect();
    let mut next = mask.cloned().unwrap_or(MaskStyle::default());
    if frames.is_empty() {
        next.keyframes = None;
    } else {
        next.keyframes = Some(frames);
    }
    next
}

/// Turns animation off, freezing the shape currently on screen.
#[must_use]
pub fn clear_mask_transitions(mask: Option<&MaskStyle>, time: f64) -> MaskStyle {
    let mut next = mask.cloned().unwrap_or(MaskStyle::default());
    next.shape = mask_shape_at(mask, time);
    next.keyframes = None;
    next
}

/// A zoom segment created at the playhead with sane, editable defaults.
#[must_use]
pub fn create_zoom_segment(time: f64, duration: f64, scale: f64) -> ZoomSegment {
    let start = ((finite(time, 0.0) * 100.0).round() / 100.0).max(0.0);
    let end = ((start + duration.max(0.4)) * 100.0).round() / 100.0;
    ZoomSegment {
        id: ZoomId::from(ezdit_model::fresh_id().as_str()),
        start,
        end,
        scale: clamp(finite(scale, ZOOM_DEFAULT_SCALE), ZOOM_MIN, ZOOM_MAX),
        focus: ZoomFocus::default(),
        spotlight: Some(default_spotlight()),
        ease: Some(ZoomEase::Spring),
        effect: None,
        ramp_in: Some(ZOOM_DEFAULT_LEAD_IN),
        ramp_out: Some(ZOOM_DEFAULT_TAIL),
        clicks: None,
        focus_width: None,
        focus_height: None,
        extra: Extra::new(),
    }
}

/// A blur block created at the playhead.
#[must_use]
pub fn create_blur_block(start: f64) -> BlurBlock {
    let start = finite(start, 0.0).max(0.0);
    BlurBlock {
        id: BlurBlockId::from(ezdit_model::fresh_id().as_str()),
        start,
        duration: 3.0,
        x: 0.5,
        y: 0.5,
        width: 0.28,
        height: 0.22,
        rotation: 0.0,
        strength: 0.85,
        feather: 0.12,
        radius: Some(0.22),
        follow: BlurFollowMode::Fixed,
        fade: None,
        extra: Extra::new(),
    }
}

/// An editable keystroke chip created at the playhead.
#[must_use]
pub fn create_keystroke(start: f64) -> KeystrokeChip {
    let start = finite(start, 0.0).max(0.0);
    KeystrokeChip {
        id: KeystrokeId::from(ezdit_model::fresh_id().as_str()),
        start,
        end: start + 1.2,
        text: "Enter".to_owned(),
        kind: KeystrokeKind::Key,
        keys: vec!["Enter".to_owned()],
        modifiers: KeyModifiers::default(),
        key_count: 1,
        extra: Extra::new(),
    }
}

/// Updates a keystroke chip's displayed text and parses `+`-separated key parts.
#[must_use]
pub fn retext_keystroke(chip: &KeystrokeChip, text: &str) -> KeystrokeChip {
    if chip.text == text {
        return chip.clone();
    }
    let mut next = chip.clone();
    next.text = text.to_owned();
    let mut keys: Vec<String> = text
        .split('+')
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect();
    if keys.is_empty() && !text.is_empty() {
        keys.push(text.to_owned());
    }
    next.key_count = keys.len().max(1) as u32;
    next.keys = keys;
    next
}

/// One background swatch in the inspector's preset grid.
pub struct BackgroundPreset {
    /// Shown name.
    pub name: &'static str,
    /// Start colour (or the flat colour for solid fills).
    pub from: &'static str,
    /// End colour.
    pub to: &'static str,
    /// Gradient angle in degrees.
    pub angle: f64,
    /// Optional animated shader preset.
    pub motion: Option<GradientPreset>,
}

/// The vivid preset palette: rich multi-stop colour pairs (the shader mixes
/// a brighter accent between them) so a padded canvas reads as a deliberate
/// backdrop for demos instead of a flat dark card.
pub const BACKGROUND_PRESETS: &[BackgroundPreset] = &[
    BackgroundPreset {
        name: "Sage",
        from: "#0e2a24",
        to: "#070b12",
        angle: 135.0,
        motion: None,
    },
    BackgroundPreset {
        name: "Aurora Veil",
        from: "#083344",
        to: "#7c3aed",
        angle: 120.0,
        motion: Some(GradientPreset::Aurora),
    },
    BackgroundPreset {
        name: "Sunset Coral",
        from: "#831843",
        to: "#f97316",
        angle: 135.0,
        motion: Some(GradientPreset::Sunset),
    },
    BackgroundPreset {
        name: "Electric Cobalt",
        from: "#172554",
        to: "#06b6d4",
        angle: 145.0,
        motion: Some(GradientPreset::Waves),
    },
    BackgroundPreset {
        name: "Obsidian Ember",
        from: "#292524",
        to: "#b45309",
        angle: 150.0,
        motion: Some(GradientPreset::Plasma),
    },
    BackgroundPreset {
        name: "Emerald Mesh",
        from: "#022c22",
        to: "#10b981",
        angle: 135.0,
        motion: Some(GradientPreset::Mesh),
    },
    BackgroundPreset {
        name: "Orchid Silk",
        from: "#3b0764",
        to: "#db2777",
        angle: 120.0,
        motion: Some(GradientPreset::Silk),
    },
    BackgroundPreset {
        name: "Midnight",
        from: "#0b1e3a",
        to: "#1e3a8a",
        angle: 160.0,
        motion: None,
    },
    BackgroundPreset {
        name: "Graphite",
        from: "#111827",
        to: "#374151",
        angle: 135.0,
        motion: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn caption() -> Caption {
        Caption {
            id: ezdit_model::CaptionId::from("c1"),
            start: 1.0,
            end: 3.0,
            text: "one two".to_owned(),
            words: vec![
                CaptionWord {
                    text: "one".to_owned(),
                    start: 1.0,
                    end: 2.0,
                },
                CaptionWord {
                    text: "two".to_owned(),
                    start: 2.0,
                    end: 3.0,
                },
            ],
            style: None,
            extra: Extra::new(),
        }
    }

    #[test]
    fn retime_scales_words_proportionally() {
        let next = retime_caption(&caption(), 2.0, 6.0);
        assert!((next.start - 2.0).abs() < 1e-9);
        assert!((next.end - 6.0).abs() < 1e-9);
        assert!((next.words[0].start - 2.0).abs() < 1e-9);
        assert!((next.words[0].end - 4.0).abs() < 1e-9);
        assert!((next.words[1].end - 6.0).abs() < 1e-9);
    }

    #[test]
    fn retime_clamps_to_a_sane_duration() {
        let next = retime_caption(&caption(), 1.0, 0.0);
        assert!((next.end - next.start - MIN_CAPTION_DURATION).abs() < 1e-9);
        let long = retime_caption(&caption(), 1.0, 10_000.0);
        assert!((long.end - long.start - MAX_CAPTION_DURATION).abs() < 1e-9);
        assert!((retime_caption(&caption(), 1.0, 3.0).start - 1.0).abs() < 1e-9);
    }

    #[test]
    fn retime_spreads_words_across_a_degenerate_range() {
        let mut degenerate = caption();
        degenerate.words[1].start = 1.0;
        degenerate.words[1].end = 1.0;
        let next = retime_caption(&degenerate, 4.0, 4.2);
        assert!((next.words[0].start - 4.0).abs() < 1e-9);
        assert!((next.words[1].start - 4.1).abs() < 1e-9);
    }

    #[test]
    fn mask_animation_adds_and_clears_morphs() {
        let mask = with_mask_shape(None, MaskShape::Circle, 1.234, true, 0.4);
        assert_eq!(mask.shape, MaskShape::Circle);
        let frames = mask_transitions(Some(&mask));
        assert_eq!(frames.len(), 1);
        assert!((frames[0].time - 1.23).abs() < 1e-9);

        let mask = add_mask_transition(Some(&mask), 2.5, MaskShape::Square, 0.8);
        assert_eq!(mask_transitions(Some(&mask)).len(), 2);
        assert_eq!(mask_shape_at(Some(&mask), 1.0), MaskShape::Circle);
        assert_eq!(mask_shape_at(Some(&mask), 2.0), MaskShape::Circle);
        assert_eq!(mask_shape_at(Some(&mask), 3.0), MaskShape::Square);

        let frozen = clear_mask_transitions(Some(&mask), 3.0);
        assert!(frozen.keyframes.is_none());
        assert_eq!(frozen.shape, MaskShape::Square);
    }

    #[test]
    fn mask_transition_duration_and_removal() {
        let mask = add_mask_transition(None, 1.0, MaskShape::Circle, 0.6);
        assert!((mask_transition_duration(Some(&mask)) - 0.6).abs() < 1e-9);
        let resized = set_mask_transition_duration(Some(&mask), 1.5);
        assert!((mask_transition_duration(Some(&resized)) - 1.5).abs() < 1e-9);
        let removed = remove_mask_transition(Some(&resized), 1.0);
        assert!(removed.keyframes.is_none());
        assert!((mask_transition_duration(Some(&removed)) - DEFAULT_MASK_TRANSITION).abs() < 1e-9);
    }

    #[test]
    fn zoom_segments_are_clamped_and_editable() {
        let segment = create_zoom_segment(1.239, 2.5, 9.0);
        assert!((segment.start - 1.24).abs() < 1e-9);
        assert!((segment.end - 3.74).abs() < 1e-9);
        assert!((segment.scale - ZOOM_MAX).abs() < 1e-9);
        assert_eq!(segment.focus.mode, ezdit_model::ZoomFocusMode::Auto);
    }

    #[test]
    fn caption_style_falls_back_to_panel_defaults() {
        let style = resolve_caption_style(&caption());
        assert_eq!(style.size, DEFAULT_CAPTION_SIZE);
        assert_eq!(style.font, CaptionFont::Sans);
        assert!(
            style.highlight_word,
            "the Highlight-current-word toggle shows ON by default"
        );
    }

    #[test]
    fn caption_preset_application_preserves_position_and_rematches() {
        let mut current = caption();
        current.style = Some(CaptionStyle {
            position: CaptionPosition::TopLeft,
            ..CaptionStyle::default()
        });
        for preset in ezdit_model::CAPTION_PRESETS {
            let applied = apply_caption_preset(&current, preset);
            assert_eq!(
                applied.position,
                CaptionPosition::TopLeft,
                "{} must not move the caption",
                preset.id
            );
            assert!(preset.matches(&applied), "{} applies cleanly", preset.id);
            let resolved = resolve_caption_style(&Caption {
                style: Some(applied.clone()),
                ..current.clone()
            });
            assert_eq!(resolved.text_color, applied.text_color);
            assert_eq!(resolved.background_color, applied.background_color);
            assert_eq!(resolved.highlight_color, applied.highlight_color);
            assert_eq!(resolved.font_weight, applied.font_weight);
        }
    }

    #[test]
    fn create_and_retext_caption_and_keystroke() {
        let created = create_caption(1.5);
        assert_eq!(created.text, "New caption");
        assert!((created.start - 1.5).abs() < 1e-9);
        assert!((created.end - 3.5).abs() < 1e-9);

        let edited = retext_caption(&caption(), "alpha beta gamma");
        assert_eq!(edited.text, "alpha beta gamma");
        assert_eq!(edited.words.len(), 3);
        assert_eq!(edited.words[1].text, "beta");

        let chip = create_keystroke(2.0);
        let edited_chip = retext_keystroke(&chip, "Cmd + Shift + P");
        assert_eq!(edited_chip.text, "Cmd + Shift + P");
        assert_eq!(edited_chip.keys, vec!["Cmd", "Shift", "P"]);
        assert_eq!(edited_chip.key_count, 3);
    }
}
