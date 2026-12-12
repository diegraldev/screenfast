//! Pure inspector logic ported from the PWA.
//!
//! Everything here is framework-free so the rules the panel enforces — caption retiming,
//! camera fullscreen defaults, zoom-segment defaults and background presets — are
//! unit-testable without a window.
//! The reference implementations live in `src/editor/inspector/*.ts`.

use ezdit_core::KeyModifiers;
use ezdit_model::{
    BlurBlock, BlurBlockId, BlurFollowMode, CameraFocusId, CameraFocusSegment, Caption,
    CaptionFont, CaptionPosition, CaptionStyle, CaptionWord, Extra, GradientPreset, KeystrokeChip,
    KeystrokeId, KeystrokeKind, KeystrokeOverlayStyle, Project, ZoomEase, ZoomFocus, ZoomId,
    ZoomSegment, ZoomSpotlight,
};

/// Factory corner radius for a layer, in project pixels.
pub const DEFAULT_LAYER_RADIUS: f64 = 18.0;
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
/// Default length of a camera fullscreen segment added at the playhead, in seconds.
pub const DEFAULT_CAMERA_FOCUS_DURATION: f64 = ezdit_model::DEFAULT_CAMERA_FOCUS_DURATION;
/// Caption type size used when a caption has no explicit style.
pub const DEFAULT_CAPTION_SIZE: f64 = 42.0;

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
        style.margin = custom.margin;
    }
    style
}

/// Applies a caption preset to a caption, preserving its position and
/// space-from-border so picking a look never moves the caption on screen.
#[must_use]
pub fn apply_caption_preset(
    caption: &Caption,
    preset: &ezdit_model::CaptionPreset,
) -> CaptionStyle {
    let resolved = resolve_caption_style(caption);
    let mut style = preset.style(resolved.position);
    style.margin = resolved.margin;
    style
}

/// The style the general (non-contextual) Captions card edits: the
/// project-wide default when one was picked ([`Project::caption_style`]),
/// else the first caption's resolved style, else the panel defaults.
/// Editing this style applies to every caption plus the project default
/// (see `ezdit_model::ops::set_all_caption_style`), so captions added
/// later inherit it instead of falling back to hard-coded defaults.
#[must_use]
pub fn global_caption_style(project: &Project) -> CaptionStyle {
    if let Some(style) = project.caption_style() {
        return style;
    }
    let first = project
        .captions
        .iter()
        .min_by(|a, b| a.start.total_cmp(&b.start));
    if let Some(caption) = first {
        return resolve_caption_style(caption);
    }
    CaptionStyle {
        size: DEFAULT_CAPTION_SIZE,
        ..CaptionStyle::default()
    }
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

/// A camera fullscreen segment created at the playhead: 3.0s long with the
/// default 0.45s ramps into and back out of fullscreen.
#[must_use]
pub fn create_camera_focus_segment(start: f64) -> CameraFocusSegment {
    let start = ((finite(start, 0.0) * 100.0).round() / 100.0).max(0.0);
    let end = ((start + DEFAULT_CAMERA_FOCUS_DURATION) * 100.0).round() / 100.0;
    CameraFocusSegment {
        id: CameraFocusId::from(ezdit_model::fresh_id().as_str()),
        start,
        end,
        transition_in: ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION,
        transition_out: ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION,
        extra: Extra::new(),
    }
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
    fn camera_focus_segment_created_at_the_playhead_has_default_timing() {
        let segment = create_camera_focus_segment(1.234);
        assert!((segment.start - 1.23).abs() < 1e-9);
        assert!((segment.end - segment.start - DEFAULT_CAMERA_FOCUS_DURATION).abs() < 1e-9);
        assert_eq!(
            segment.transition_in,
            ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION
        );
        assert_eq!(
            segment.transition_out,
            ezdit_model::DEFAULT_CAMERA_FOCUS_TRANSITION
        );
        assert!(!segment.id.is_empty());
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
            margin: Some(77.0),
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
            assert_eq!(
                applied.margin,
                Some(77.0),
                "{} must not reset space-from-border",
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
            assert_eq!(resolved.margin, applied.margin);
        }
    }

    #[test]
    fn global_style_prefers_project_default_then_first_caption() {
        let mut project =
            ezdit_model::Project::blank(ezdit_model::ProjectId::from("p"), "Untitled");
        // No captions, no default: panel defaults.
        let fallback = global_caption_style(&project);
        assert_eq!(fallback.size, DEFAULT_CAPTION_SIZE);
        assert_eq!(fallback.margin, None);

        // A caption exists: its resolved style is the global starting point.
        let mut styled = caption();
        styled.style = Some(CaptionStyle {
            font: CaptionFont::Mono,
            size: 60.0,
            margin: Some(12.0),
            ..CaptionStyle::default()
        });
        project.captions = vec![styled];
        let from_caption = global_caption_style(&project);
        assert_eq!(from_caption.font, CaptionFont::Mono);
        assert_eq!(from_caption.size, 60.0);
        assert_eq!(from_caption.margin, Some(12.0));

        // Once a project default exists it wins over every caption.
        project.set_caption_style(Some(CaptionStyle {
            font: CaptionFont::Serif,
            size: 33.0,
            ..CaptionStyle::default()
        }));
        let from_default = global_caption_style(&project);
        assert_eq!(from_default.font, CaptionFont::Serif);
        assert_eq!(from_default.size, 33.0);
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
