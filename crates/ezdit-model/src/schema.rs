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

/// Visual treatment of a zoom: flat, or a perspective tilt of the screen plane.
///
/// Stored per segment ([`ZoomSegment::effect`], `None` inherits the project default from
/// [`Project::zoom_effect`]) and as the project-wide default for new/inheriting segments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZoomEffect {
    /// Clean flat 2D spring zoom (the original behaviour, no tilt).
    #[default]
    Classic,
    /// Smooth 3D perspective tilt angled toward the zoom focus point.
    #[serde(rename = "tilt-3d")]
    Tilt3d,
    /// Stronger cinematic orbit that leans with the focus offset.
    #[serde(rename = "dynamic-3d")]
    Dynamic3d,
    /// Subtle push-in with a gentle upward pitch (dolly/crane depth feel).
    Dolly,
    /// Organic micro-drift with a soft perspective tilt while zoomed in.
    Float,
}

impl ZoomEffect {
    /// Every effect, in picker order.
    pub const ALL: [ZoomEffect; 5] = [
        ZoomEffect::Classic,
        ZoomEffect::Tilt3d,
        ZoomEffect::Dynamic3d,
        ZoomEffect::Dolly,
        ZoomEffect::Float,
    ];

    /// Short picker label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ZoomEffect::Classic => "Classic",
            ZoomEffect::Tilt3d => "Tilt 3D",
            ZoomEffect::Dynamic3d => "Dynamic 3D",
            ZoomEffect::Dolly => "Dolly",
            ZoomEffect::Float => "Float",
        }
    }

    /// Stable machine name, identical to the serde form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            ZoomEffect::Classic => "classic",
            ZoomEffect::Tilt3d => "tilt-3d",
            ZoomEffect::Dynamic3d => "dynamic-3d",
            ZoomEffect::Dolly => "dolly",
            ZoomEffect::Float => "float",
        }
    }

    /// Eased perspective tilt for one frame.
    ///
    /// `weight` is the zoom envelope (`0` at 1×, `1` fully zoomed); `focus_x`/`focus_y` are the
    /// normalized zoom focus (`0.5` = canvas centre); `time` drives only the [`Self::Float`]
    /// micro-drift. Pitch/yaw are radians about the layer centre and `perspective` is a distance
    /// factor relative to the layer's long side (`0.0` = orthographic, never divide by it).
    /// At `weight <= 0` every effect is exactly the identity, so zoom-out can never snap.
    #[must_use]
    pub fn tilt(self, weight: f64, focus_x: f64, focus_y: f64, time: f64) -> ZoomTilt {
        let w = if weight.is_finite() {
            weight.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if w <= 0.0 || self == ZoomEffect::Classic {
            return ZoomTilt::IDENTITY;
        }
        let offset = |value: f64| {
            if value.is_finite() {
                ((value - 0.5) * 2.0).clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        let ox = offset(focus_x);
        let oy = offset(focus_y);
        let t = if time.is_finite() { time } else { 0.0 };
        let (pitch, yaw, perspective) = match self {
            ZoomEffect::Classic => (0.0, 0.0, 0.0),
            ZoomEffect::Tilt3d => (-oy * 0.07 + 0.045, ox * 0.10, 3.4),
            ZoomEffect::Dynamic3d => (-oy * 0.15 + 0.07, ox * 0.20, 2.7),
            ZoomEffect::Dolly => (0.075 - oy * 0.02, ox * 0.03, 4.2),
            ZoomEffect::Float => (
                0.03 - oy * 0.04 + (t * 0.47).cos() * 0.014,
                ox * 0.05 + (t * 0.6).sin() * 0.018,
                3.8,
            ),
        };
        ZoomTilt {
            pitch: pitch * w,
            yaw: yaw * w,
            perspective,
        }
    }
}

/// One frame of perspective tilt derived from a [`ZoomEffect`].
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomTilt {
    /// Rotation about the horizontal axis, radians.
    #[serde(default)]
    pub pitch: f64,
    /// Rotation about the vertical axis, radians.
    #[serde(default)]
    pub yaw: f64,
    /// Perspective distance as a multiple of the layer's long side; `0.0` disables division.
    #[serde(default)]
    pub perspective: f64,
}

impl ZoomTilt {
    /// No tilt, no perspective division.
    pub const IDENTITY: Self = Self {
        pitch: 0.0,
        yaw: 0.0,
        perspective: 0.0,
    };

    /// `true` when this tilt leaves every point where it found it.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.pitch == 0.0 && self.yaw == 0.0 && self.perspective == 0.0
    }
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
    /// Legacy transparent-cutout flag. Kept so documents written before webcam
    /// background blur existed still load; an explicit `background_blur` wins,
    /// otherwise `matte: true` maps onto background blur (see
    /// [`ClipEffects::background_blur_enabled`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matte_softness: Option<f64>,
    /// Blur the webcam background behind the speaker (speaker stays sharp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_blur: Option<bool>,
    /// Background blur strength in `0..=1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_blur_strength: Option<f64>,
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
            background_blur: None,
            background_blur_strength: None,
        }
    }
}

impl ClipEffects {
    /// Whether webcam background blur is on.
    ///
    /// An explicit `backgroundBlur` wins; documents that only stored the legacy
    /// cutout flag (`matte: true`) map onto blur so they render cleanly instead
    /// of suddenly showing a transparent cutout.
    #[must_use]
    pub fn background_blur_enabled(self) -> bool {
        self.background_blur
            .unwrap_or_else(|| self.matte.unwrap_or(false))
    }

    /// Background blur strength in `0..=1` (legacy `matteSoftness` is the fallback).
    #[must_use]
    pub fn background_blur_strength_value(self) -> f64 {
        let strength = self
            .background_blur_strength
            .unwrap_or_else(|| self.matte_softness.unwrap_or(0.5));
        if strength.is_finite() {
            strength.clamp(0.0, 1.0)
        } else {
            0.5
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
///
/// The colour/plate fields are additive and optional: documents written before
/// caption presets existed omit them and render with the theme defaults, so
/// older and newer projects round-trip unchanged.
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
    /// CSS colour for inactive words (e.g. `#ffffff`); `None` uses the theme.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<String>,
    /// CSS colour of the text outline/stroke; `None` uses the theme shadow only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<String>,
    /// Text outline width in authored pixels (1080p reference).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_width: Option<f64>,
    /// CSS colour of the plate behind the caption block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
    /// Plate opacity in `0..=1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_opacity: Option<f64>,
    /// Plate corner radius in authored pixels (1080p reference).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_radius: Option<f64>,
    /// CSS colour for the karaoke active word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_color: Option<String>,
    /// Font weight override (100..=900); `None` follows the font family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_weight: Option<u32>,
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
            text_color: None,
            outline_color: None,
            outline_width: None,
            background_color: None,
            background_opacity: None,
            background_radius: None,
            highlight_color: None,
            font_weight: None,
        }
    }
}

/// One curated caption look, shown in the Captions panel as a visual
/// mini-preview card and applied as a single undoable style edit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionPreset {
    /// Stable identifier (`clean`, `bold-viral`, …).
    pub id: &'static str,
    /// Display name shown under the preview card.
    pub name: &'static str,
    /// Font family token.
    pub font: CaptionFont,
    /// Authored font size (1080p reference).
    pub size: f64,
    /// Inactive-word colour (CSS hex).
    pub text_color: &'static str,
    /// Text outline colour (CSS hex), when the look strokes its words.
    pub outline_color: Option<&'static str>,
    /// Text outline width in authored pixels.
    pub outline_width: Option<f64>,
    /// Plate colour behind the caption block (CSS hex).
    pub background_color: &'static str,
    /// Plate opacity in `0..=1`.
    pub background_opacity: f64,
    /// Plate corner radius in authored pixels.
    pub background_radius: f64,
    /// Karaoke active-word colour (CSS hex).
    pub highlight_color: &'static str,
    /// Font weight override.
    pub font_weight: u32,
}

impl CaptionPreset {
    /// Materialises this preset as a [`CaptionStyle`] at the given position.
    ///
    /// Applying a preset preserves the caption's existing placement, so the
    /// caller passes the caption's current position (or `Bottom` for a fresh one).
    #[must_use]
    pub fn style(&self, position: CaptionPosition) -> CaptionStyle {
        CaptionStyle {
            font: self.font,
            size: self.size,
            position,
            highlight_word: true,
            text_color: Some(self.text_color.to_owned()),
            outline_color: self.outline_color.map(str::to_owned),
            outline_width: self.outline_width,
            background_color: Some(self.background_color.to_owned()),
            background_opacity: Some(self.background_opacity),
            background_radius: Some(self.background_radius),
            highlight_color: Some(self.highlight_color.to_owned()),
            font_weight: Some(self.font_weight),
        }
    }

    /// Whether `style` matches this preset on every field the preset defines
    /// (position is placement, not part of the look, and is ignored).
    #[must_use]
    pub fn matches(&self, style: &CaptionStyle) -> bool {
        let candidate = self.style(style.position);
        candidate.font == style.font
            && candidate.size == style.size
            && candidate.text_color == style.text_color
            && candidate.outline_color == style.outline_color
            && candidate.outline_width == style.outline_width
            && candidate.background_color == style.background_color
            && candidate.background_opacity == style.background_opacity
            && candidate.background_radius == style.background_radius
            && candidate.highlight_color == style.highlight_color
            && candidate.font_weight == style.font_weight
    }
}

/// The curated caption presets, in panel order.
pub const CAPTION_PRESETS: &[CaptionPreset] = &[
    CaptionPreset {
        id: "clean",
        name: "Clean",
        font: CaptionFont::Sans,
        size: 48.0,
        text_color: "#ffffff",
        outline_color: None,
        outline_width: None,
        background_color: "#000000",
        background_opacity: 0.55,
        background_radius: 14.0,
        highlight_color: "#ffd166",
        font_weight: 600,
    },
    CaptionPreset {
        id: "bold-viral",
        name: "Bold Viral",
        font: CaptionFont::Sans,
        size: 58.0,
        text_color: "#ffffff",
        outline_color: Some("#000000"),
        outline_width: Some(6.0),
        background_color: "#000000",
        background_opacity: 0.35,
        background_radius: 10.0,
        highlight_color: "#ffe600",
        font_weight: 800,
    },
    CaptionPreset {
        id: "cinematic",
        name: "Cinematic",
        font: CaptionFont::Serif,
        size: 44.0,
        text_color: "#f3ead8",
        outline_color: Some("#000000"),
        outline_width: Some(2.0),
        background_color: "#000000",
        background_opacity: 0.45,
        background_radius: 4.0,
        highlight_color: "#d4af37",
        font_weight: 500,
    },
    CaptionPreset {
        id: "glass-pill",
        name: "Glass Pill",
        font: CaptionFont::Sans,
        size: 44.0,
        text_color: "#ffffff",
        outline_color: None,
        outline_width: None,
        background_color: "#2b3440",
        background_opacity: 0.55,
        background_radius: 999.0,
        highlight_color: "#9be3ff",
        font_weight: 600,
    },
    CaptionPreset {
        id: "neon-outline",
        name: "Neon Outline",
        font: CaptionFont::Sans,
        size: 52.0,
        text_color: "#00f5d4",
        outline_color: Some("#ff00a8"),
        outline_width: Some(5.0),
        background_color: "#000000",
        background_opacity: 0.0,
        background_radius: 0.0,
        highlight_color: "#ffea00",
        font_weight: 800,
    },
    CaptionPreset {
        id: "high-contrast",
        name: "High Contrast",
        font: CaptionFont::Sans,
        size: 52.0,
        text_color: "#ffffff",
        outline_color: Some("#000000"),
        outline_width: Some(4.0),
        background_color: "#000000",
        background_opacity: 0.88,
        background_radius: 0.0,
        highlight_color: "#ffff00",
        font_weight: 700,
    },
    CaptionPreset {
        id: "minimal-mono",
        name: "Minimal Mono",
        font: CaptionFont::Mono,
        size: 40.0,
        text_color: "#e8e8e8",
        outline_color: None,
        outline_width: None,
        background_color: "#111111",
        background_opacity: 0.6,
        background_radius: 6.0,
        highlight_color: "#7cffb2",
        font_weight: 600,
    },
];

/// Looks up a caption preset by id.
#[must_use]
pub fn caption_preset(id: &str) -> Option<&'static CaptionPreset> {
    CAPTION_PRESETS.iter().find(|preset| preset.id == id)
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
    /// Off by default for new projects/recordings; a payload that omits the
    /// field stays off, an explicit value always wins.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub position: KeystrokePosition,
    #[serde(default = "default_keystroke_size")]
    pub size: f64,
    #[serde(default = "default_keystroke_opacity")]
    pub opacity: f64,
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
            enabled: false,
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
    /// Per-segment zoom effect; `None` inherits [`Project::zoom_effect`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<ZoomEffect>,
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

/// Extra-map key holding the project-wide default [`ZoomEffect`].
pub const ZOOM_EFFECT_KEY: &str = "zoomEffect";

impl ZoomSegment {
    /// The effect that actually renders: this segment's override, else the project default.
    #[must_use]
    pub fn resolved_effect(&self, global: ZoomEffect) -> ZoomEffect {
        self.effect.unwrap_or(global)
    }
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

    /// The project-wide default zoom effect for segments without their own override.
    ///
    /// Persisted in the extra map under [`ZOOM_EFFECT_KEY`] (the same backwards-compatible
    /// home as the CLI zoom settings), so projects written before this field existed read
    /// back as [`ZoomEffect::Classic`] and round-trip unchanged apart from the new key
    /// when a non-default effect is chosen.
    #[must_use]
    pub fn zoom_effect(&self) -> ZoomEffect {
        self.extra
            .get(ZOOM_EFFECT_KEY)
            .and_then(|value| serde_json::from_value::<ZoomEffect>(value.clone()).ok())
            .unwrap_or_default()
    }

    /// Sets the project-wide default zoom effect; [`ZoomEffect::Classic`] removes the key.
    pub fn set_zoom_effect(&mut self, effect: ZoomEffect) {
        if effect == ZoomEffect::Classic {
            self.extra.remove(ZOOM_EFFECT_KEY);
        } else if let Ok(value) = serde_json::to_value(effect) {
            self.extra.insert(ZOOM_EFFECT_KEY.to_owned(), value);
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

    #[test]
    fn keystroke_overlay_is_off_by_default_but_explicit_values_win() {
        assert!(!KeystrokeOverlayStyle::default().enabled);
        let omitted: KeystrokeOverlayStyle =
            serde_json::from_value(serde_json::json!({})).expect("empty style parses");
        assert!(!omitted.enabled, "a payload without the field stays off");
        let on: KeystrokeOverlayStyle =
            serde_json::from_value(serde_json::json!({ "enabled": true }))
                .expect("explicit on parses");
        assert!(on.enabled, "an explicit true stays on");
        let off: KeystrokeOverlayStyle =
            serde_json::from_value(serde_json::json!({ "enabled": false }))
                .expect("explicit off parses");
        assert!(!off.enabled);
    }

    #[test]
    fn caption_presets_are_distinct_and_apply_cleanly() {
        assert!(
            CAPTION_PRESETS.len() >= 6,
            "at least six curated presets ship"
        );
        let mut ids: Vec<&str> = CAPTION_PRESETS.iter().map(|preset| preset.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), CAPTION_PRESETS.len(), "preset ids are unique");
        for preset in CAPTION_PRESETS {
            let style = preset.style(CaptionPosition::TopLeft);
            assert_eq!(style.position, CaptionPosition::TopLeft);
            assert_eq!(style.text_color.as_deref(), Some(preset.text_color));
            assert!(
                preset.matches(&style),
                "{} matches after applying",
                preset.id
            );
            // Preset styles round-trip through serde.
            let json = serde_json::to_value(&style).expect("preset style serialises");
            let back: CaptionStyle = serde_json::from_value(json).expect("preset style parses");
            assert_eq!(back, style, "{} round-trips", preset.id);
        }
        assert!(caption_preset("bold-viral").is_some());
        assert!(caption_preset("nope").is_none());
        // A pre-preset payload (no colour fields) still parses with theme defaults.
        let legacy: CaptionStyle =
            serde_json::from_value(serde_json::json!({ "font": "sans", "size": 48 }))
                .expect("legacy style parses");
        assert!(legacy.text_color.is_none());
        assert!(legacy.background_color.is_none());
        assert!(legacy.font_weight.is_none());
    }

    #[test]
    fn webcam_background_blur_maps_legacy_matte_cleanly() {
        let plain = ClipEffects::default();
        assert!(!plain.background_blur_enabled());
        assert!((plain.background_blur_strength_value() - 0.5).abs() < 1e-12);

        // Old projects stored only the cutout flag: it now means blur.
        let legacy = ClipEffects {
            matte: Some(true),
            matte_softness: Some(0.6),
            ..ClipEffects::default()
        };
        assert!(legacy.background_blur_enabled());
        assert!((legacy.background_blur_strength_value() - 0.6).abs() < 1e-12);

        // An explicit new field always wins over the legacy flag.
        let off = ClipEffects {
            background_blur: Some(false),
            background_blur_strength: Some(0.25),
            ..legacy
        };
        assert!(!off.background_blur_enabled());
        assert!((off.background_blur_strength_value() - 0.25).abs() < 1e-12);

        // Strength is clamped into range.
        let wild = ClipEffects {
            background_blur_strength: Some(4.0),
            ..ClipEffects::default()
        };
        assert_eq!(wild.background_blur_strength_value(), 1.0);

        // The new fields round-trip; the legacy-only payload parses as before.
        let json = serde_json::to_value(off).expect("effects serialise");
        assert_eq!(json["backgroundBlur"], false);
        let back: ClipEffects = serde_json::from_value(json).expect("effects parse");
        assert_eq!(back, off);
        let legacy_json = serde_json::json!({ "matte": true, "matteSoftness": 0.6 });
        let parsed: ClipEffects =
            serde_json::from_value(legacy_json).expect("legacy effects parse");
        assert!(parsed.background_blur_enabled());
    }

    #[test]
    fn zoom_effect_serde_names_round_trip() {
        for effect in ZoomEffect::ALL {
            let value = serde_json::to_value(effect).expect("serialises");
            assert_eq!(value, serde_json::json!(effect.as_str()));
            let back: ZoomEffect = serde_json::from_value(value).expect("parses");
            assert_eq!(back, effect);
        }
        // The 3D names keep their hyphen (not `tilt3d`).
        assert_eq!(
            serde_json::to_value(ZoomEffect::Tilt3d).expect("serialises"),
            serde_json::json!("tilt-3d")
        );
        assert_eq!(
            serde_json::from_value::<ZoomEffect>(serde_json::json!("dynamic-3d")).expect("parses"),
            ZoomEffect::Dynamic3d
        );
    }

    #[test]
    fn zoom_effect_missing_fields_default_to_classic_and_inherit() {
        // A pre-effect project: no `zoomEffect` key, segments without `effect`.
        let mut project: Project =
            serde_json::from_value(serde_json::json!({ "id": "p1", "name": "Old" }))
                .expect("old project parses");
        assert_eq!(project.zoom_effect(), ZoomEffect::Classic);
        let segment: ZoomSegment = serde_json::from_value(serde_json::json!({
            "id": "z1", "start": 0.0, "end": 2.0, "scale": 1.5
        }))
        .expect("old segment parses");
        assert_eq!(segment.effect, None);
        let json = serde_json::to_value(&segment).expect("serialises");
        assert!(json.get("effect").is_none(), "None stays omitted: {json}");
        project.set_zoom_effect(ZoomEffect::Tilt3d);
        assert_eq!(project.zoom_effect(), ZoomEffect::Tilt3d);
        let round_tripped: Project =
            serde_json::from_value(serde_json::to_value(&project).expect("serialises"))
                .expect("round-trips");
        assert_eq!(round_tripped.zoom_effect(), ZoomEffect::Tilt3d);
        let mut classic = round_tripped;
        classic.set_zoom_effect(ZoomEffect::Classic);
        assert_eq!(classic.zoom_effect(), ZoomEffect::Classic);
        assert!(classic.extra.get(ZOOM_EFFECT_KEY).is_none());
    }

    #[test]
    fn zoom_segment_effect_overrides_the_global_default() {
        let segment: ZoomSegment = serde_json::from_value(serde_json::json!({
            "id": "z1", "start": 0.0, "end": 2.0, "scale": 1.5, "effect": "dolly"
        }))
        .expect("parses");
        assert_eq!(segment.effect, Some(ZoomEffect::Dolly));
        assert_eq!(
            segment.resolved_effect(ZoomEffect::Classic),
            ZoomEffect::Dolly
        );
        assert_eq!(
            segment.resolved_effect(ZoomEffect::Dynamic3d),
            ZoomEffect::Dolly
        );
        let inheriting: ZoomSegment = serde_json::from_value(serde_json::json!({
            "id": "z2", "start": 0.0, "end": 2.0, "scale": 1.5
        }))
        .expect("parses");
        assert_eq!(
            inheriting.resolved_effect(ZoomEffect::Float),
            ZoomEffect::Float
        );
    }

    #[test]
    fn zoom_tilt_is_identity_at_rest_and_symmetric_in_focus() {
        for effect in ZoomEffect::ALL {
            assert!(
                effect.tilt(0.0, 0.25, 0.75, 3.0).is_identity(),
                "{effect:?} must be flat at weight 0"
            );
        }
        assert!(ZoomEffect::Classic.tilt(1.0, 0.0, 1.0, 3.0).is_identity());
        let right = ZoomEffect::Dynamic3d.tilt(1.0, 1.0, 0.5, 0.0);
        let left = ZoomEffect::Dynamic3d.tilt(1.0, 0.0, 0.5, 0.0);
        assert!(right.yaw > 0.0 && left.yaw < 0.0);
        assert!((right.yaw + left.yaw).abs() < 1e-12);
        let top = ZoomEffect::Tilt3d.tilt(1.0, 0.5, 0.0, 0.0);
        let bottom = ZoomEffect::Tilt3d.tilt(1.0, 0.5, 1.0, 0.0);
        assert!(top.pitch > bottom.pitch);
        assert!(right.perspective > 0.0);
    }
}
