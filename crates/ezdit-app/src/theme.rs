//! ezdit's dark "bone + steel" design tokens.
//!
//! Values mirror the `@theme` block in the TypeScript stylesheet so the native shell looks the
//! same as the PWA it replaces. Rune colours are linear-light; the CSS values are sRGB hex, so
//! [`rune::color::hex`] decodes them once at startup into [`Palette`].

use std::sync::LazyLock;

use rune::Color;
use rune::color::hex;

/// Every colour the shell uses, resolved once.
///
/// The set mirrors the PWA's `@theme` tokens in full; later cards (timeline lanes, ML badges)
/// read the entries the shell does not paint yet.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// App background.
    pub canvas: Color,
    /// A panel below the header.
    pub surface: Color,
    /// Header, rail and status bar.
    pub panel: Color,
    /// A raised panel section.
    pub panel_raised: Color,
    /// Hovered rows and pressed toggles.
    pub raised: Color,
    /// Hover wash.
    pub hover: Color,
    /// Floating surfaces.
    pub overlay: Color,
    /// Input fields.
    pub field: Color,
    /// Sunken wells.
    pub sunken: Color,
    /// Loading skeleton.
    pub skeleton: Color,
    /// Scrim behind dialogs.
    pub scrim: Color,

    /// Default hairline.
    pub line: Color,
    /// Emphasised divider.
    pub line_strong: Color,
    /// Control outline.
    pub line_control: Color,
    /// Accent-tinted divider.
    pub line_accent: Color,

    /// Primary text.
    pub ink: Color,
    /// Secondary text.
    pub muted: Color,
    /// Tertiary text.
    pub faint: Color,
    /// Disabled text and icons.
    pub ghost: Color,

    /// Primary action fill.
    pub bone: Color,
    /// Primary action hover.
    pub bone_hover: Color,
    /// Text on bone.
    pub bone_ink: Color,

    /// Steel signal (selection, focus, links).
    pub steel: Color,
    /// Steel highlight.
    pub steel_bright: Color,
    /// Steel dim.
    pub steel_dim: Color,
    /// Text on steel.
    pub steel_ink: Color,
    /// Soft steel wash.
    pub steel_soft: Color,

    /// Destructive signal.
    pub danger: Color,
    /// Destructive text on dark.
    pub danger_ink: Color,
    /// Soft destructive wash.
    pub danger_soft: Color,
    /// Recording / warning signal.
    pub warning: Color,
    /// Soft warning wash.
    pub warning_soft: Color,
    /// Success signal.
    pub success: Color,
    /// Soft success wash.
    pub success_soft: Color,
    /// Informational signal.
    pub info: Color,

    /// Screen track lane fill.
    pub lane_screen: Color,
    /// Webcam track lane fill.
    pub lane_webcam: Color,
    /// Audio track lane fill.
    pub lane_audio: Color,
    /// Caption lane fill.
    pub lane_caption: Color,
    /// Zoom lane fill.
    pub lane_zoom: Color,
    /// Blur / effects lane fill.
    pub lane_blur: Color,
    /// Keystroke lane fill.
    pub lane_keys: Color,
    /// SFX lane fill.
    pub lane_sfx: Color,

    /// Screen / video clip accent.
    pub accent_screen: Color,
    /// Webcam clip accent.
    pub accent_webcam: Color,
    /// Audio clip accent.
    pub accent_audio: Color,
    /// Caption accent.
    pub accent_caption: Color,
    /// Zoom accent.
    pub accent_zoom: Color,
    /// Blur / effects accent.
    pub accent_blur: Color,
    /// Keystroke accent.
    pub accent_keys: Color,
    /// SFX accent.
    pub accent_sfx: Color,

    /// Dark clip beds for video tracks, in track order (Video 1..4, then cycling).
    pub video_lanes: [Color; 4],
    /// Vivid accents for video tracks, in track order (Video 1..4, then cycling).
    pub video_accents: [Color; 4],
    /// Dark clip beds for audio tracks, in track order (Audio 1..4, then cycling).
    pub audio_lanes: [Color; 4],
    /// Vivid accents for audio tracks, in track order (Audio 1..4, then cycling).
    pub audio_accents: [Color; 4],
}

fn css(value: &str) -> Color {
    // Every value below is compile-time CSS; a malformed one falls back to transparent.
    hex(value).unwrap_or_default()
}

/// The one palette instance.
pub static PALETTE: LazyLock<Palette> = LazyLock::new(|| Palette {
    canvas: css("#080807"),
    surface: css("#0c0c0b"),
    panel: css("#10100f"),
    panel_raised: css("#151513"),
    raised: css("#1b1b18"),
    hover: css("#22221f"),
    overlay: css("#262521"),
    field: css("#0a0a09"),
    sunken: css("#090908"),
    skeleton: css("#171715"),
    scrim: css("#050504cc"),

    line: css("#ffffff0f"),
    line_strong: css("#ffffff1c"),
    line_control: css("#6b6459"),
    line_accent: css("#a9bcc93d"),

    ink: css("#f2efe9"),
    muted: css("#ada79d"),
    faint: css("#827c72"),
    ghost: css("#5a544b"),

    bone: css("#e9e4d8"),
    bone_hover: css("#f4f0e6"),
    bone_ink: css("#141310"),

    steel: css("#a9bcc9"),
    steel_bright: css("#c4d4de"),
    steel_dim: css("#8598a6"),
    steel_ink: css("#0b1014"),
    steel_soft: css("#a9bcc91f"),

    danger: css("#c97a6b"),
    danger_ink: css("#e0a396"),
    danger_soft: css("#c97a6b1f"),
    warning: css("#c9a25f"),
    warning_soft: css("#c9a25f1f"),
    success: css("#8fae96"),
    success_soft: css("#8fae961f"),
    info: css("#93a9b8"),

    // Timeline pills: a deep saturated bed with a vivid edge, so each element type reads at a
    // glance on the dark canvas without turning the lane into a muddy grey. Every track index
    // and lane role owns a distinct hue (adjacent tracks never share one), and every bed stays
    // dark enough that the bone ink text keeps a >= 4.5:1 contrast ratio on it.
    lane_screen: css("#172b63"),
    lane_webcam: css("#073b2f"),
    lane_audio: css("#3a1a63"),
    lane_caption: css("#0b364e"),
    lane_zoom: css("#574006"),
    lane_blur: css("#57091d"),
    lane_keys: css("#0a4a2a"),
    lane_sfx: css("#5c0e44"),

    accent_screen: css("#5b9dff"),
    accent_webcam: css("#2fe0a5"),
    accent_audio: css("#c77dff"),
    accent_caption: css("#7dd3fc"),
    accent_zoom: css("#ffcf3f"),
    accent_blur: css("#ff3355"),
    accent_keys: css("#63f2b3"),
    accent_sfx: css("#ff4fd8"),

    // Video tracks cycle cobalt blue -> emerald -> cyan -> indigo.
    video_lanes: [
        css("#172b63"),
        css("#073b2f"),
        css("#06374a"),
        css("#2a2160"),
    ],
    video_accents: [
        css("#5b9dff"),
        css("#2fe0a5"),
        css("#38d9f5"),
        css("#9a8cff"),
    ],
    // Audio tracks cycle violet -> amber -> coral rose -> lime.
    audio_lanes: [
        css("#3a1a63"),
        css("#5e2a05"),
        css("#5e1224"),
        css("#2e4a07"),
    ],
    audio_accents: [
        css("#c77dff"),
        css("#ff9e45"),
        css("#ff6b7a"),
        css("#a3e635"),
    ],
});

/// Returns the palette.
pub fn palette() -> &'static Palette {
    &PALETTE
}

/// The `(bed, accent)` colour pair for the `index`-th video track (0-based, cycling).
#[must_use]
pub fn video_track_color(index: usize) -> (Color, Color) {
    let p = palette();
    let slot = index % p.video_lanes.len();
    (p.video_lanes[slot], p.video_accents[slot])
}

/// The `(bed, accent)` colour pair for the `index`-th audio track (0-based, cycling).
#[must_use]
pub fn audio_track_color(index: usize) -> (Color, Color) {
    let p = palette();
    let slot = index % p.audio_lanes.len();
    (p.audio_lanes[slot], p.audio_accents[slot])
}

/// The `(bed, accent)` colour pair for the unified SFX lane.
#[must_use]
pub fn sfx_color() -> (Color, Color) {
    let p = palette();
    (p.lane_sfx, p.accent_sfx)
}

/// The `(bed, accent)` colour pair for zoom blocks.
#[must_use]
pub fn zoom_color() -> (Color, Color) {
    let p = palette();
    (p.lane_zoom, p.accent_zoom)
}

/// The `(bed, accent)` colour pair for blur blocks.
#[must_use]
pub fn blur_color() -> (Color, Color) {
    let p = palette();
    (p.lane_blur, p.accent_blur)
}

/// The `(bed, accent)` colour pair for camera fullscreen blocks (the webcam hue).
#[must_use]
pub fn camera_focus_color() -> (Color, Color) {
    let p = palette();
    (p.lane_webcam, p.accent_webcam)
}

/// The `(bed, accent)` colour pair for caption blocks.
#[must_use]
pub fn caption_color() -> (Color, Color) {
    let p = palette();
    (p.lane_caption, p.accent_caption)
}

/// The `(bed, accent)` colour pair for keystroke blocks.
#[must_use]
pub fn keys_color() -> (Color, Color) {
    let p = palette();
    (p.lane_keys, p.accent_keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn distance(a: Color, b: Color) -> f32 {
        let dr = a.r - b.r;
        let dg = a.g - b.g;
        let db = a.b - b.b;
        (dr * dr + dg * dg + db * db).sqrt()
    }

    fn luminance(c: Color) -> f32 {
        // `Color` channels are linear-light, so luminance is a plain weighted sum.
        0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let (hi, lo) = (
            luminance(a).max(luminance(b)),
            luminance(a).min(luminance(b)),
        );
        (hi + 0.05) / (lo + 0.05)
    }

    /// Every channel's accent, in first-cycle order: 4 video, 4 audio, then the special lanes.
    fn all_accents() -> Vec<(&'static str, Color)> {
        let p = palette();
        let mut out: Vec<(&'static str, Color)> = vec![
            ("Video 1", p.video_accents[0]),
            ("Video 2", p.video_accents[1]),
            ("Video 3", p.video_accents[2]),
            ("Video 4", p.video_accents[3]),
            ("Audio 1", p.audio_accents[0]),
            ("Audio 2", p.audio_accents[1]),
            ("Audio 3", p.audio_accents[2]),
            ("Audio 4", p.audio_accents[3]),
            ("SFX", p.accent_sfx),
            ("Zoom", p.accent_zoom),
            ("Blur", p.accent_blur),
            ("Captions", p.accent_caption),
            ("Keys", p.accent_keys),
        ];
        out.dedup_by(|a, b| a.1 == b.1);
        out
    }

    #[test]
    fn adjacent_tracks_always_differ() {
        for index in 0..8 {
            let (_, a) = video_track_color(index);
            let (_, b) = video_track_color(index + 1);
            assert_ne!(a, b, "video tracks {index} and {} differ", index + 1);
            assert!(
                distance(a, b) > 0.15,
                "adjacent video accents {index} {} are visibly distinct (distance {})",
                index + 1,
                distance(a, b)
            );
            let (_, a) = audio_track_color(index);
            let (_, b) = audio_track_color(index + 1);
            assert_ne!(a, b, "audio tracks {index} and {} differ", index + 1);
            assert!(
                distance(a, b) > 0.15,
                "adjacent audio accents {index} {} are visibly distinct (distance {})",
                index + 1,
                distance(a, b)
            );
        }
        // The first cycle is the documented palette, in order.
        let p = palette();
        assert_eq!(video_track_color(0), (p.lane_screen, p.accent_screen));
        assert_eq!(video_track_color(1), (p.lane_webcam, p.accent_webcam));
        assert_eq!(audio_track_color(0), (p.lane_audio, p.accent_audio));
        assert_eq!(sfx_color(), (p.lane_sfx, p.accent_sfx));
        assert_eq!(zoom_color(), (p.lane_zoom, p.accent_zoom));
        assert_eq!(blur_color(), (p.lane_blur, p.accent_blur));
        assert_eq!(caption_color(), (p.lane_caption, p.accent_caption));
        assert_eq!(keys_color(), (p.lane_keys, p.accent_keys));
    }

    #[test]
    fn every_channel_has_its_own_accent() {
        let accents = all_accents();
        assert_eq!(
            accents.len(),
            13,
            "13 distinct channel accents: {accents:?}"
        );
        for pair in accents.windows(2) {
            assert_ne!(
                pair[0].1, pair[1].1,
                "{} and {} accents differ",
                pair[0].0, pair[1].0
            );
        }
        for (index, (name, accent)) in accents.iter().enumerate() {
            for (other_name, other) in &accents[index + 1..] {
                assert_ne!(accent, other, "{name} accent differs from {other_name}");
            }
        }
    }

    #[test]
    fn ink_text_stays_legible_on_every_bed() {
        let p = palette();
        let mut beds: Vec<(&str, Color)> = vec![
            ("SFX", p.lane_sfx),
            ("Zoom", p.lane_zoom),
            ("Blur", p.lane_blur),
            ("Captions", p.lane_caption),
            ("Keys", p.lane_keys),
        ];
        for index in 0..4 {
            beds.push(("video", p.video_lanes[index]));
            beds.push(("audio", p.audio_lanes[index]));
        }
        for (name, bed) in beds {
            let ratio = contrast(p.ink, bed);
            assert!(
                ratio >= 4.5,
                "{name} bed keeps ink text at >= 4.5:1 contrast (got {ratio:.2})"
            );
        }
    }
}

/// Fixed shell geometry in points, matching the PWA.
pub mod metrics {
    /// Header height.
    pub const HEADER_H: f32 = 48.0;
    /// Status bar height.
    pub const STATUS_H: f32 = 24.0;
    /// Collapsed panel rail width.
    pub const RAIL_W: f32 = 40.0;
    /// The vertical icon rail that switches the consolidated options panel.
    pub const ICON_RAIL_W: f32 = 68.0;
    /// Consolidated left options panel default width.
    pub const MEDIA_W: f32 = 360.0;
    /// Consolidated left options panel minimum width.
    pub const MEDIA_MIN: f32 = 300.0;
    /// Consolidated left options panel maximum width.
    pub const MEDIA_MAX: f32 = 460.0;
    /// Inspector default width.
    pub const INSPECTOR_W: f32 = 288.0;
    /// Inspector minimum width.
    pub const INSPECTOR_MIN: f32 = 264.0;
    /// Inspector maximum width.
    pub const INSPECTOR_MAX: f32 = 360.0;
    /// Timeline default height.
    pub const TIMELINE_H: f32 = 304.0;
    /// Timeline minimum height.
    pub const TIMELINE_MIN: f32 = 168.0;
    /// Timeline maximum height.
    pub const TIMELINE_MAX: f32 = 520.0;
    /// Splitter hit thickness.
    pub const SPLITTER: f32 = 5.0;
}

/// Shared motion presets: quick with a touch of settle.
pub mod motion {
    use rune::Spring;

    /// Panel collapse and hover.
    pub const PANEL: Spring = Spring::new(0.28, 0.06);
    /// Buttons and toggles.
    pub const CONTROL: Spring = Spring::new(0.2, 0.0);
    /// Entering overlays.
    pub const OVERLAY: Spring = Spring::new(0.26, 0.12);
}
