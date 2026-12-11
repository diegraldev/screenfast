//! The project schema.
//!
//! This mirrors `src/state/schema.ts` byte for byte in JSON: camelCase keys, optional fields
//! omitted when absent, and unknown fields preserved through `#[serde(flatten)] extra` maps.
//! [`PROJECT_VERSION`] is `2`; version `1` documents still load because every additive field is
//! optional and migrations fill defaults (see `ezdit-model`'s migration module).

use ezdit_core::{
    AssetId, BlurBlockId, CaptionId, ClipId, KeyModifiers, KeystrokeId, ProjectId, TrackId, ZoomId,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Current project format version. Version 2 adds the persisted `assets` array.
pub const PROJECT_VERSION: u32 = 2;

/// A map of fields this build does not know, preserved for round-tripping.
pub type Extra = Map<String, Value>;

/// The kind of content a track holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackKind {
    /// Visual clips.
    #[default]
    Video,
    /// Audio clips.
    Audio,
}

/// The kind of source a clip shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipKind {
    /// A screen recording.
    Screen,
    /// A webcam recording.
    Webcam,
    /// A regular video file.
    Video,
    /// A still image.
    Image,
    /// An audio file.
    Audio,
}

/// Keyframe interpolation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Easing {
    /// Constant rate.
    #[default]
    Linear,
    /// Smooth at both ends.
    EaseInOut,
}

/// Shader-rendered animated gradient backgrounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GradientPreset {
    /// Slow northern lights.
    Aurora,
    /// Soft mesh gradient.
    Mesh,
    /// Rolling waves.
    Waves,
    /// Plasma field.
    Plasma,
    /// Warm sunset.
    Sunset,
    /// Silk folds.
    Silk,
}

/// Linear or radial gradient backgrounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GradientMode {
    /// Straight gradient along `angle`.
    #[default]
    Linear,
    /// Radial gradient from the centre.
    Radial,
}

/// Background fill behind every layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackgroundType {
    /// Procedural or CSS-style gradient.
    Gradient,
    /// Flat colour.
    Color,
    /// Still image.
    Image,
    /// Looping video.
    Video,
}

/// Shape of a layer mask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskShape {
    /// Rounded rectangle.
    #[default]
    Rounded,
    /// Circle.
    Circle,
    /// Rounded square.
    Square,
    /// Sharp rectangle.
    Rectangle,
    /// No mask.
    Full,
}

/// Device chrome drawn around a screen clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceFrameKind {
    /// macOS window.
    Macos,
    /// Browser window.
    Browser,
    /// Laptop bezel.
    Laptop,
    /// Phone bezel.
    Phone,
}

/// How a blur block decides where its centre sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlurFollowMode {
    /// Fixed authored centre.
    #[default]
    Fixed,
    /// Follows the smoothed pointer.
    Cursor,
    /// Follows the active zoom focus.
    Zoom,
}

/// Caption font family token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionFont {
    /// Sans-serif stack.
    #[default]
    Sans,
    /// Serif stack.
    Serif,
    /// Monospace stack.
    Mono,
}

/// Caption placement on the 3×3 anchor grid.
///
/// The legacy `Top`/`Middle`/`Bottom` variants are the centred column of the grid
/// (top-centre, centre, bottom-centre); the remaining variants address the corners and
/// the middle-left/right cells. Serialized values stay additive, so older documents
/// (`top`, `middle`, `bottom`) load unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptionPosition {
    /// Top third, centred (legacy `top`).
    Top,
    /// Middle third, centred (legacy `middle`).
    Middle,
    /// Bottom third, centred (legacy `bottom`).
    #[default]
    Bottom,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Middle-left.
    MiddleLeft,
    /// Middle-right.
    MiddleRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom-right corner.
    BottomRight,
}

impl CaptionPosition {
    /// The nine grid cells in reading order: TL, TC, TR, ML, C, MR, BL, BC, BR.
    pub const ALL9: [Self; 9] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::MiddleLeft,
        Self::Middle,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::Bottom,
        Self::BottomRight,
    ];

    /// Index of this cell in [`Self::ALL9`].
    #[must_use]
    pub fn index9(self) -> usize {
        Self::ALL9
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(7)
    }

    /// Human-readable cell name for the 9-point grid.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top left",
            Self::Top => "Top centre",
            Self::TopRight => "Top right",
            Self::MiddleLeft => "Middle left",
            Self::Middle => "Centre",
            Self::MiddleRight => "Middle right",
            Self::BottomLeft => "Bottom left",
            Self::Bottom => "Bottom centre",
            Self::BottomRight => "Bottom right",
        }
    }

    /// Normalized anchor point (`0..1`, origin top-left) this cell centres a block on.
    #[must_use]
    pub fn anchor(self) -> (f64, f64) {
        let x = match self {
            Self::TopLeft | Self::MiddleLeft | Self::BottomLeft => 0.0,
            Self::Top | Self::Middle | Self::Bottom => 0.5,
            Self::TopRight | Self::MiddleRight | Self::BottomRight => 1.0,
        };
        let y = match self {
            Self::TopLeft | Self::Top | Self::TopRight => 0.0,
            Self::MiddleLeft | Self::Middle | Self::MiddleRight => 0.5,
            Self::BottomLeft | Self::Bottom | Self::BottomRight => 1.0,
        };
        (x, y)
    }

    /// Horizontal alignment: `0.0` left, `0.5` centre, `1.0` right.
    #[must_use]
    pub fn align_x(self) -> f64 {
        self.anchor().0
    }

    /// Vertical row: `0.0` top, `0.5` middle, `1.0` bottom.
    #[must_use]
    pub fn align_y(self) -> f64 {
        self.anchor().1
    }
}

/// Where the keystroke overlay sits inside the frame, on the 3×3 anchor grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeystrokePosition {
    /// Bottom-left corner.
    #[default]
    BottomLeft,
    /// Bottom centre.
    BottomCenter,
    /// Bottom-right corner.
    BottomRight,
    /// Top-left corner.
    TopLeft,
    /// Top-right corner.
    TopRight,
    /// Top centre.
    TopCenter,
    /// Middle-left.
    MiddleLeft,
    /// Centre.
    MiddleCenter,
    /// Middle-right.
    MiddleRight,
}

impl KeystrokePosition {
    /// The nine grid cells in reading order: TL, TC, TR, ML, C, MR, BL, BC, BR.
    pub const ALL9: [Self; 9] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::MiddleLeft,
        Self::MiddleCenter,
        Self::MiddleRight,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];

    /// Index of this cell in [`Self::ALL9`].
    #[must_use]
    pub fn index9(self) -> usize {
        Self::ALL9
            .iter()
            .position(|candidate| *candidate == self)
            .unwrap_or(7)
    }

    /// Human-readable cell name for the 9-point grid.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "Top left",
            Self::TopCenter => "Top centre",
            Self::TopRight => "Top right",
            Self::MiddleLeft => "Middle left",
            Self::MiddleCenter => "Centre",
            Self::MiddleRight => "Middle right",
            Self::BottomLeft => "Bottom left",
            Self::BottomCenter => "Bottom centre",
            Self::BottomRight => "Bottom right",
        }
    }

    /// Normalized anchor point (`0..1`, origin top-left) this cell anchors to.
    #[must_use]
    pub fn anchor(self) -> (f64, f64) {
        let x = match self {
            Self::TopLeft | Self::MiddleLeft | Self::BottomLeft => 0.0,
            Self::TopCenter | Self::MiddleCenter | Self::BottomCenter => 0.5,
            Self::TopRight | Self::MiddleRight | Self::BottomRight => 1.0,
        };
        let y = match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight => 0.0,
            Self::MiddleLeft | Self::MiddleCenter | Self::MiddleRight => 0.5,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => 1.0,
        };
        (x, y)
    }

    /// Horizontal alignment: `0.0` left, `0.5` centre, `1.0` right.
    #[must_use]
    pub fn align_x(self) -> f64 {
        self.anchor().0
    }

    /// Vertical row: `0.0` top, `0.5` middle, `1.0` bottom.
    #[must_use]
    pub fn align_y(self) -> f64 {
        self.anchor().1
    }
}

/// How an auto-zoom block picks its focus point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ZoomFocusMode {
    /// Follows the smoothed cursor.
    #[default]
    Auto,
    /// Stays on the authored point.
    Fixed,
}

/// Zoom ramp easing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ZoomEase {
    /// Constant rate.
    Linear,
    /// Smooth at both ends.
    EaseInOut,
    /// Critically damped spring.
    #[default]
    Spring,
}

/// Minimalist cursor theme rendered by the compositor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CursorStyle {
    /// Crisp graphite arrow with a bone outline.
    #[default]
    Precise,
    /// Soft bone dot with a translucent graphite halo.
    Soft,
    /// Hollow bone arrow/ring outline only.
    Outline,
    /// The recorded native OS cursor shape (white fill, dark outline),
    /// following the telemetry shape track. Shown even when the synthetic
    /// cursor toggle is off, so turning the synthetic cursor off reveals the
    /// native cursor instead of no cursor — the recorded pixels never carry
    /// the native cursor themselves on metadata captures.
    Native,
}

/// Keystroke chip classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeystrokeKind {
    /// A shortcut such as `Ctrl+Shift+P`.
    Shortcut,
    /// A run of typed characters.
    Typing,
    /// A single key press.
    Key,
}

/// A keyframed value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Keyframe<T = f64> {
    /// Seconds on the timeline.
    pub time: f64,
    /// Value at `time`.
    pub value: T,
    /// Interpolation towards the next keyframe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easing: Option<Easing>,
}

/// Normalized crop inside the source media, `0..1`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropRect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// Placement of one layer in project pixels.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transform {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale: f64,
    pub rotation: f64,
    pub opacity: f64,
    pub radius: f64,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            scale: 1.0,
            rotation: 0.0,
            opacity: 1.0,
            radius: 0.0,
        }
    }
}

/// Optional drop-shadow override.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shadow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_y: Option<f64>,
}

/// Per-clip effect switches.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipEffects {
    #[serde(default)]
    pub cursor: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_style: Option<CursorStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_size: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_idle_hide: Option<f64>,
    #[serde(default)]
    pub motion_blur: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte_softness: Option<f64>,
}

impl Default for ClipEffects {
    fn default() -> Self {
        Self {
            cursor: false,
            cursor_style: None,
            cursor_size: None,
            cursor_idle_hide: None,
            motion_blur: 0.0,
            matte: None,
            matte_softness: None,
        }
    }
}

impl ClipEffects {
    /// Whether a cursor overlay is drawn for this clip: the synthetic cursor
    /// when toggled on, or the recorded native cursor (style [`CursorStyle::Native`])
    /// even when the synthetic toggle is off.
    #[must_use]
    pub fn cursor_visible(&self) -> bool {
        self.cursor || self.cursor_style == Some(CursorStyle::Native)
    }
}

/// One shape transition in a mask animation.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskKeyframe {
    pub time: f64,
    pub shape: MaskShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easing: Option<Easing>,
}

/// Shape mask applied to a layer, primarily the webcam.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskStyle {
    #[serde(default)]
    pub shape: MaskShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feather: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyframes: Option<Vec<MaskKeyframe>>,
}

/// Device chrome around a screen clip.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFrame {
    #[serde(rename = "type")]
    pub kind: DeviceFrameKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Animated scale / position keyframes on a clip.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipKeyframes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Vec<Keyframe>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Vec<Keyframe>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<Vec<Keyframe>>,
}

/// A single clip on a track.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub id: ClipId,
    #[serde(default)]
    pub name: String,
    pub kind: ClipKind,
    pub start: f64,
    pub duration: f64,
    #[serde(default)]
    pub source_in: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_id: Option<AssetId>,
    #[serde(default)]
    pub transform: Transform,
    #[serde(default)]
    pub keyframes: ClipKeyframes,
    #[serde(default = "default_volume")]
    pub volume: f64,
    #[serde(default)]
    pub fade_in: f64,
    #[serde(default)]
    pub fade_out: f64,
    #[serde(default)]
    pub video_fade_in: f64,
    #[serde(default)]
    pub video_fade_out: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crossfade: Option<f64>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub effects: ClipEffects,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<Shadow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop: Option<CropRect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<MaskStyle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<DeviceFrame>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

const fn default_volume() -> f64 {
    1.0
}

/// A track: an ordered list of clips plus mute/lock state.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub id: TrackId,
    #[serde(default)]
    pub kind: TrackKind,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub clips: Vec<Clip>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Background fill behind every layer.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Background {
    #[serde(rename = "type", default = "default_background_type")]
    pub kind: BackgroundType,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default = "default_gradient_angle")]
    pub angle: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub blur: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient: Option<GradientMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<GradientPreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_id: Option<AssetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding: Option<f64>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

const fn default_background_type() -> BackgroundType {
    BackgroundType::Gradient
}

const fn default_gradient_angle() -> f64 {
    135.0
}

impl Default for Background {
    fn default() -> Self {
        Self {
            kind: BackgroundType::Gradient,
            from: "#151513".to_owned(),
            to: "#10100f".to_owned(),
            angle: 135.0,
            url: None,
            blur: 0.0,
            gradient: None,
            preset: None,
            asset_id: None,
            duration: None,
            padding: None,
            extra: Extra::new(),
        }
    }
}

/// A timeline-level blur / redaction region.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlurBlock {
    pub id: BlurBlockId,
    pub start: f64,
    pub duration: f64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub rotation: f64,
    pub strength: f64,
    pub feather: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<f64>,
    #[serde(default)]
    pub follow: BlurFollowMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade: Option<f64>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One word with its timing inside a caption.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionWord {
    /// The word text.
    pub text: String,
    /// Speech start in seconds on the timeline.
    pub start: f64,
    /// Speech end in seconds on the timeline.
    pub end: f64,
}

/// Caption typography.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptionStyle {
    #[serde(default)]
    pub font: CaptionFont,
    #[serde(default = "default_caption_size")]
    pub size: f64,
    #[serde(default)]
    pub position: CaptionPosition,
    #[serde(default = "default_highlight_word")]
    pub highlight_word: bool,
}

const fn default_caption_size() -> f64 {
    48.0
}

/// Karaoke word highlighting is on unless a style explicitly turns it off.
const fn default_highlight_word() -> bool {
    true
}

impl Default for CaptionStyle {
    fn default() -> Self {
        Self {
            font: CaptionFont::Sans,
            size: default_caption_size(),
            position: CaptionPosition::Bottom,
            highlight_word: true,
        }
    }
}

/// A per-item placement override for a caption or keystroke chip, set by dragging the
/// item on the preview canvas.
///
/// `x`/`y` are the item's centre as a normalized canvas point (`0..1`); `scale` is a
/// uniform size multiplier over the item's styled size. The override is stored in the
/// item's preserved-unknown-fields map (`placementX`, `placementY`, `placementScale`)
/// so documents round-trip it without a schema-version bump, and picking a global
/// 9-point anchor clears every override (see `ops::set_all_caption_positions`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextPlacement {
    /// Normalized centre X (`0..1` across the canvas).
    pub x: f64,
    /// Normalized centre Y (`0..1` down the canvas).
    pub y: f64,
    /// Uniform size multiplier over the styled size (`>= 0.1`).
    pub scale: f64,
}

/// Extra-map key holding a [`TextPlacement`] centre X.
pub const PLACEMENT_X_KEY: &str = "placementX";
/// Extra-map key holding a [`TextPlacement`] centre Y.
pub const PLACEMENT_Y_KEY: &str = "placementY";
/// Extra-map key holding a [`TextPlacement`] scale.
pub const PLACEMENT_SCALE_KEY: &str = "placementScale";

fn placement_from_extra(extra: &Extra) -> Option<TextPlacement> {
    let x = extra.get(PLACEMENT_X_KEY)?.as_f64()?;
    let y = extra.get(PLACEMENT_Y_KEY)?.as_f64()?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let scale = extra
        .get(PLACEMENT_SCALE_KEY)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0);
    Some(TextPlacement {
        x: x.clamp(0.0, 1.0),
        y: y.clamp(0.0, 1.0),
        scale: scale.clamp(0.1, 8.0),
    })
}

fn placement_into_extra(extra: &mut Extra, placement: Option<TextPlacement>) {
    match placement {
        Some(placement) => {
            let clamp01 = |value: f64, fallback: f64| {
                if value.is_finite() {
                    value.clamp(0.0, 1.0)
                } else {
                    fallback
                }
            };
            extra.insert(
                PLACEMENT_X_KEY.to_owned(),
                Value::from(clamp01(placement.x, 0.5)),
            );
            extra.insert(
                PLACEMENT_Y_KEY.to_owned(),
                Value::from(clamp01(placement.y, 0.5)),
            );
            let scale = if placement.scale.is_finite() && placement.scale > 0.0 {
                placement.scale.clamp(0.1, 8.0)
            } else {
                1.0
            };
            extra.insert(PLACEMENT_SCALE_KEY.to_owned(), Value::from(scale));
        }
        None => {
            extra.remove(PLACEMENT_X_KEY);
            extra.remove(PLACEMENT_Y_KEY);
            extra.remove(PLACEMENT_SCALE_KEY);
        }
    }
}

/// A timed caption block.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Caption {
    pub id: CaptionId,
    pub start: f64,
    pub end: f64,
    pub text: String,
    #[serde(default)]
    pub words: Vec<CaptionWord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<CaptionStyle>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Caption {
    /// The per-item placement override set by dragging this caption on the preview,
    /// if any. A global 9-point pick clears it.
    #[must_use]
    pub fn placement(&self) -> Option<TextPlacement> {
        placement_from_extra(&self.extra)
    }

    /// Returns this caption with the given placement override (`None` clears it).
    #[must_use]
    pub fn with_placement(mut self, placement: Option<TextPlacement>) -> Self {
        placement_into_extra(&mut self.extra, placement);
        self
    }
}

/// Overlay presentation for keystroke chips.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeystrokeOverlayStyle {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub position: KeystrokePosition,
    #[serde(default = "default_keystroke_size")]
    pub size: f64,
    #[serde(default = "default_keystroke_opacity")]
    pub opacity: f64,
}

const fn default_true() -> bool {
    true
}

const fn default_keystroke_size() -> f64 {
    30.0
}

const fn default_keystroke_opacity() -> f64 {
    0.92
}

impl Default for KeystrokeOverlayStyle {
    fn default() -> Self {
        Self {
            enabled: true,
            position: KeystrokePosition::BottomLeft,
            size: default_keystroke_size(),
            opacity: default_keystroke_opacity(),
        }
    }
}

/// An editable keystroke chip on the Keys lane.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeystrokeChip {
    pub id: KeystrokeId,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub kind: KeystrokeKind,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub modifiers: KeyModifiers,
    #[serde(default)]
    pub key_count: u32,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

impl KeystrokeChip {
    /// The per-item placement override set by dragging this chip on the preview,
    /// if any. A global 9-point pick clears it.
    #[must_use]
    pub fn placement(&self) -> Option<TextPlacement> {
        placement_from_extra(&self.extra)
    }

    /// Returns this chip with the given placement override (`None` clears it).
    #[must_use]
    pub fn with_placement(mut self, placement: Option<TextPlacement>) -> Self {
        placement_into_extra(&mut self.extra, placement);
        self
    }
}

/// Zoom block focus.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomFocus {
    #[serde(default)]
    pub mode: ZoomFocusMode,
    #[serde(default = "default_half")]
    pub x: f64,
    #[serde(default = "default_half")]
    pub y: f64,
}

const fn default_half() -> f64 {
    0.5
}

impl Default for ZoomFocus {
    fn default() -> Self {
        Self {
            mode: ZoomFocusMode::Auto,
            x: default_half(),
            y: default_half(),
        }
    }
}

/// Optional dimmed surround while a zoom is active.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomSpotlight {
    pub enabled: bool,
    pub dim: f64,
    pub radius: f64,
    pub feather: f64,
}

/// An editable zoom block on the Effects lane.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomSegment {
    pub id: ZoomId,
    pub start: f64,
    pub end: f64,
    pub scale: f64,
    #[serde(default)]
    pub focus: ZoomFocus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spotlight: Option<ZoomSpotlight>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ease: Option<ZoomEase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_in: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_out: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clicks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus_height: Option<f64>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Project canvas dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Canvas {
    /// Width in pixels.
    #[serde(default = "default_canvas_width")]
    pub width: u32,
    /// Height in pixels.
    #[serde(default = "default_canvas_height")]
    pub height: u32,
    /// Frame rate.
    #[serde(default = "default_canvas_fps")]
    pub fps: f64,
}

const fn default_canvas_width() -> u32 {
    1920
}

const fn default_canvas_height() -> u32 {
    1080
}

const fn default_canvas_fps() -> f64 {
    60.0
}

impl Default for Canvas {
    fn default() -> Self {
        Self {
            width: default_canvas_width(),
            height: default_canvas_height(),
            fps: default_canvas_fps(),
        }
    }
}

/// What kind of data an asset contains.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    /// Video with or without audio.
    Video,
    /// Audio only.
    Audio,
    /// Still image.
    Image,
}

/// Clockwise display rotation in degrees.
pub type Rotation = u32;

/// Persisted metadata for one media asset.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetMetadata {
    pub kind: MediaKind,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_codec: Option<String>,
    #[serde(default)]
    pub has_video: bool,
    #[serde(default)]
    pub has_audio: bool,
    #[serde(default)]
    pub rotation: Rotation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<f64>,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub mime_type: String,
}

impl AssetMetadata {
    /// Creates metadata for a still image.
    #[must_use]
    pub fn image(width: u32, height: u32, mime_type: impl Into<String>) -> Self {
        Self {
            kind: MediaKind::Image,
            duration: 0.0,
            width,
            height,
            fps: None,
            video_codec: None,
            audio_codec: None,
            has_video: true,
            has_audio: false,
            rotation: 0,
            sample_rate: None,
            channels: None,
            bitrate: None,
            file_size: 0,
            mime_type: mime_type.into(),
        }
    }
}

/// A media asset stored in the project bundle.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAsset {
    pub id: AssetId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abs_path: Option<String>,
    pub fingerprint: String,
    pub metadata: AssetMetadata,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The complete project document.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(default = "default_project_version")]
    pub version: u32,
    pub id: ProjectId,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub canvas: Canvas,
    #[serde(default)]
    pub background: Background,
    #[serde(default)]
    pub tracks: Vec<Track>,
    #[serde(default)]
    pub captions: Vec<Caption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zooms: Option<Vec<ZoomSegment>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blurs: Option<Vec<BlurBlock>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keystrokes: Option<Vec<KeystrokeChip>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keystroke_style: Option<KeystrokeOverlayStyle>,
    /// Persisted assets, introduced in version 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assets: Option<Vec<ProjectAsset>>,
    /// Unknown fields preserved for round-tripping.
    #[serde(flatten)]
    pub extra: Extra,
}

const fn default_project_version() -> u32 {
    1
}

impl Project {
    /// Creates a blank 1080p60 project.
    #[must_use]
    pub fn blank(id: ProjectId, name: impl Into<String>) -> Self {
        Self {
            version: PROJECT_VERSION,
            id,
            name: name.into(),
            created_at: String::new(),
            updated_at: String::new(),
            canvas: Canvas::default(),
            background: Background::default(),
            tracks: Vec::new(),
            captions: Vec::new(),
            zooms: None,
            blurs: None,
            keystrokes: None,
            keystroke_style: None,
            assets: None,
            extra: Extra::new(),
        }
    }

    /// Iterates every clip on every track.
    pub fn clips(&self) -> impl Iterator<Item = &Clip> {
        self.tracks.iter().flat_map(|track| track.clips.iter())
    }

    /// Finds a clip by id.
    #[must_use]
    pub fn find_clip(&self, clip_id: &ClipId) -> Option<&Clip> {
        self.clips().find(|clip| &clip.id == clip_id)
    }

    /// Finds the track containing a clip.
    #[must_use]
    pub fn find_track_of_clip(&self, clip_id: &ClipId) -> Option<&Track> {
        self.tracks
            .iter()
            .find(|track| track.clips.iter().any(|clip| &clip.id == clip_id))
    }

    /// Returns the timeline end of the last clip or keystroke block, at least one second.
    #[must_use]
    pub fn duration(&self) -> f64 {
        let clips = self
            .clips()
            .map(|clip| clip.start + clip.duration)
            .fold(0.0f64, f64::max);
        let keys = self
            .keystrokes
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|chip| chip.end)
            .fold(0.0f64, f64::max);
        clips.max(keys).max(1.0)
    }

    /// Returns the clip visible at `time` on a track, honouring `start <= t < start + duration`.
    #[must_use]
    pub fn clip_at_time(track: &Track, time: f64) -> Option<&Clip> {
        track
            .clips
            .iter()
            .find(|clip| time >= clip.start && time < clip.start + clip.duration)
    }

    /// Returns the clip's source time for a timeline time.
    ///
    /// This is intentionally the only timeline→source mapping in the workspace. It matches
    /// `timelineToSource` in `src/engine/media/time.ts` exactly: callers clamp to the clip's
    /// visible range when they need to.
    #[must_use]
    pub fn timeline_to_source(clip: &Clip, time: f64) -> f64 {
        clip.source_in + (time - clip.start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_highlight_defaults_on_and_respects_an_explicit_off() {
        assert!(
            CaptionStyle::default().highlight_word,
            "default style highlights"
        );
        let defaulted: CaptionStyle =
            serde_json::from_value(serde_json::json!({})).expect("empty style parses");
        assert!(
            defaulted.highlight_word,
            "a style payload without the field highlights"
        );
        let off: CaptionStyle =
            serde_json::from_value(serde_json::json!({ "highlightWord": false }))
                .expect("explicit off parses");
        assert!(!off.highlight_word, "an explicit false stays off");
    }

    #[test]
    fn optional_fields_are_omitted() {
        let project = Project::blank(ProjectId::from("p"), "Untitled");
        let json = serde_json::to_value(&project).expect("serialises");
        assert_eq!(json["version"], PROJECT_VERSION);
        assert!(json.get("zooms").is_none());
        assert!(json.get("assets").is_none());
        assert!(json.get("keystrokeStyle").is_none());
    }

    #[test]
    fn duration_covers_clips_and_keystrokes() {
        let mut project = Project::blank(ProjectId::from("p"), "Untitled");
        project.tracks.push(Track {
            id: TrackId::from("t"),
            kind: TrackKind::Video,
            name: "Video".into(),
            muted: false,
            locked: false,
            clips: vec![Clip {
                id: ClipId::from("c"),
                name: "Clip".into(),
                kind: ClipKind::Screen,
                start: 2.0,
                duration: 3.0,
                source_in: 1.0,
                media_id: None,
                transform: Transform::default(),
                keyframes: ClipKeyframes::default(),
                volume: 1.0,
                fade_in: 0.0,
                fade_out: 0.0,
                video_fade_in: 0.0,
                video_fade_out: 0.0,
                crossfade: None,
                muted: false,
                effects: ClipEffects::default(),
                shadow: None,
                crop: None,
                mask: None,
                frame: None,
                extra: Extra::new(),
            }],
            extra: Extra::new(),
        });
        assert_eq!(project.duration(), 5.0);
        let clip = project.find_clip(&ClipId::from("c")).expect("clip");
        assert!((Project::timeline_to_source(clip, 3.0) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn timeline_to_source_matches_typescript_without_clamping() {
        let mut clip = Clip {
            id: ClipId::from("c"),
            name: "Clip".into(),
            kind: ClipKind::Screen,
            start: 2.0,
            duration: 3.0,
            source_in: 1.0,
            media_id: None,
            transform: Transform::default(),
            keyframes: ClipKeyframes::default(),
            volume: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            video_fade_in: 0.0,
            video_fade_out: 0.0,
            crossfade: None,
            muted: false,
            effects: ClipEffects::default(),
            shadow: None,
            crop: None,
            mask: None,
            frame: None,
            extra: Extra::new(),
        };
        // `timelineToSource(clip, t) = sourceIn + (t - start)` for every `t`, including outside
        // the clip's visible range; callers clamp when the clip is not active.
        assert_eq!(Project::timeline_to_source(&clip, 0.0), -1.0);
        assert_eq!(Project::timeline_to_source(&clip, 2.0), 1.0);
        assert_eq!(Project::timeline_to_source(&clip, 5.0), 4.0);
        assert_eq!(Project::timeline_to_source(&clip, 9.0), 8.0);
        clip.source_in = 0.5;
        assert_eq!(Project::timeline_to_source(&clip, 4.0), 2.5);
    }
}
