//! The project schema.
//!
//! This mirrors `src/state/schema.ts` byte for byte in JSON: camelCase keys, optional fields
//! omitted when absent, and unknown fields preserved through `#[serde(flatten)] extra` maps.
//! [`PROJECT_VERSION`] is `2`; version `1` documents still load because every additive field is
//! optional and migrations fill defaults (see `ezdit-model`'s migration module).

use ezdit_core::{
    AssetId, BlurBlockId, CameraFocusId, CaptionId, ClipId, KeyModifiers, KeystrokeId, ProjectId,
    TrackId, ZoomId,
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

/// Visual treatment of a zoom. The six effects are deliberately distinct channels,
/// not six strengths of one tilt: flat, an orbiting 3D stage, a counter-panning
/// parallax depth, a vertical crane push, a living handheld sway, and an optical
/// lens pop. Every channel is driven by the same eased zoom envelope and is exactly
/// the identity at `weight == 0`, so zoom-out never snaps.
///
/// Stored per segment ([`ZoomSegment::effect`], `None` inherits the project default from
/// [`Project::zoom_effect`]) and as the project-wide default for new/inheriting segments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ZoomEffect {
    /// Clean flat 2D spring zoom (the original behaviour, no tilt).
    #[default]
    Classic,
    /// Unmistakable 3D perspective orbit angled toward the zoom focus point, with an
    /// elevated shadow opposite the tilt so the window floats in 3D space.
    #[serde(rename = "tilt-3d")]
    Tilt3d,
    /// Dramatic multi-plane depth: the window shifts and leans toward the focus while
    /// the background counter-pans and scales on a separate, softly blurred plane.
    #[serde(rename = "dynamic-3d")]
    Dynamic3d,
    /// Cinematic forward/vertical crane push-in: gentle upward pitch, a subtle
    /// Z-roll toward the focus and a slower background drift.
    Dolly,
    /// Living handheld camera while zoomed: continuous multi-frequency
    /// pitch/yaw/roll sway with a gentle window/background differential drift.
    Float,
    /// Optical macro lens pop: subtle barrel distortion and a soft focus vignette
    /// centred near the zoom focus, plus a small forward bow.
    Lens,
}

impl ZoomEffect {
    /// Every effect, in picker order.
    pub const ALL: [ZoomEffect; 6] = [
        ZoomEffect::Classic,
        ZoomEffect::Tilt3d,
        ZoomEffect::Dynamic3d,
        ZoomEffect::Dolly,
        ZoomEffect::Float,
        ZoomEffect::Lens,
    ];

    /// Short picker label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ZoomEffect::Classic => "Classic",
            ZoomEffect::Tilt3d => "3D Stage",
            ZoomEffect::Dynamic3d => "Parallax",
            ZoomEffect::Dolly => "Dolly",
            ZoomEffect::Float => "Float",
            ZoomEffect::Lens => "Lens Focus",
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
            ZoomEffect::Lens => "lens",
        }
    }

    /// Eased zoom dynamics for one frame: tilt/roll, window shift and lift, shadow
    /// shift, background parallax (offset + scale + depth-of-field blur boost) and
    /// optical lens distortion/vignette.
    ///
    /// `weight` is the zoom envelope (`0` at 1×, `1` fully zoomed); `focus_x`/`focus_y` are the
    /// normalized zoom focus (`0.5` = canvas centre); `time` drives only the [`Self::Float`]
    /// sway. Pitch/yaw/roll are radians about the layer centre and `perspective` is a distance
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
        // Full-strength channels per effect (before the envelope). Each effect owns a
        // different combination so the six looks are unmistakable side by side:
        // Tilt3d orbits, Dynamic3d counter-pans the background, Dolly cranes up,
        // Float sways with time, Lens distorts optically.
        let full = match self {
            ZoomEffect::Classic => ZoomTilt::IDENTITY,
            ZoomEffect::Tilt3d => ZoomTilt {
                pitch: -oy * 0.18 + 0.24,
                yaw: ox * 0.28,
                roll: -ox * 0.03,
                perspective: 2.1,
                window_offset_x: ox * 0.012,
                window_offset_y: oy * 0.008 - 0.004,
                window_lift: 0.7,
                shadow_offset_x: -ox * 0.03,
                shadow_offset_y: 0.035,
                shadow_lift: 0.7,
                bg_offset_x: -ox * 0.02,
                bg_offset_y: -oy * 0.015,
                bg_scale: 1.02,
                bg_blur_boost: 0.15,
                lens_distortion: 0.0,
                lens_vignette: 0.0,
            },
            ZoomEffect::Dynamic3d => ZoomTilt {
                pitch: -oy * 0.30 + 0.12,
                yaw: ox * 0.38,
                roll: -ox * 0.07,
                perspective: 1.9,
                window_offset_x: ox * 0.035,
                window_offset_y: oy * 0.025 - 0.006,
                window_lift: 1.0,
                shadow_offset_x: -ox * 0.045,
                shadow_offset_y: 0.05,
                shadow_lift: 1.0,
                bg_offset_x: -ox * 0.08,
                bg_offset_y: -oy * 0.06,
                bg_scale: 1.08,
                bg_blur_boost: 0.55,
                lens_distortion: 0.0,
                lens_vignette: 0.0,
            },
            ZoomEffect::Dolly => ZoomTilt {
                pitch: 0.14 - oy * 0.05,
                yaw: ox * 0.06,
                roll: ox * 0.05,
                perspective: 3.2,
                window_offset_x: ox * 0.006,
                window_offset_y: -0.018 + oy * 0.008,
                window_lift: 0.35,
                shadow_offset_x: -ox * 0.01,
                shadow_offset_y: 0.02,
                shadow_lift: 0.35,
                bg_offset_x: -ox * 0.008,
                bg_offset_y: 0.012,
                bg_scale: 1.03,
                bg_blur_boost: 0.25,
                lens_distortion: 0.0,
                lens_vignette: 0.0,
            },
            ZoomEffect::Float => {
                let sway_x = (t * 0.43).sin() * 0.012 + (t * 1.07).sin() * 0.005;
                let sway_y = (t * 0.51).cos() * 0.010 + (t * 1.31).sin() * 0.004;
                ZoomTilt {
                    pitch: 0.04 - oy * 0.06
                        + (t * 0.47).cos() * 0.035
                        + (t * 1.13 + 1.3).cos() * 0.018,
                    yaw: ox * 0.08 + (t * 0.6).sin() * 0.04 + (t * 1.31).sin() * 0.02,
                    roll: (t * 0.53 + 0.7).sin() * 0.045 + (t * 1.7).sin() * 0.015,
                    perspective: 2.8,
                    window_offset_x: sway_x + ox * 0.006,
                    window_offset_y: sway_y + oy * 0.005 - 0.004,
                    window_lift: 0.3,
                    shadow_offset_x: -sway_x * 0.8,
                    shadow_offset_y: 0.015,
                    shadow_lift: 0.3,
                    // The background trails the window (differential drift), so the
                    // frame feels like a physical handheld camera, not a flat pan.
                    bg_offset_x: -sway_x * 0.6 - ox * 0.01,
                    bg_offset_y: -sway_y * 0.6 - oy * 0.008,
                    bg_scale: 1.02,
                    bg_blur_boost: 0.1,
                    lens_distortion: 0.0,
                    lens_vignette: 0.0,
                }
            }
            ZoomEffect::Lens => ZoomTilt {
                pitch: -oy * 0.08 + 0.03,
                yaw: ox * 0.10,
                roll: -ox * 0.02,
                perspective: 2.6,
                window_offset_x: ox * 0.008,
                window_offset_y: oy * 0.006,
                window_lift: 0.45,
                shadow_offset_x: -ox * 0.015,
                shadow_offset_y: 0.022,
                shadow_lift: 0.45,
                bg_offset_x: -ox * 0.02,
                bg_offset_y: -oy * 0.015,
                bg_scale: 1.015,
                bg_blur_boost: 0.2,
                lens_distortion: 0.22,
                lens_vignette: 0.55,
            },
        };
        ZoomTilt {
            pitch: full.pitch * w,
            yaw: full.yaw * w,
            roll: full.roll * w,
            perspective: full.perspective,
            window_offset_x: full.window_offset_x * w,
            window_offset_y: full.window_offset_y * w,
            window_lift: full.window_lift * w,
            shadow_offset_x: full.shadow_offset_x * w,
            shadow_offset_y: full.shadow_offset_y * w,
            shadow_lift: full.shadow_lift * w,
            bg_offset_x: full.bg_offset_x * w,
            bg_offset_y: full.bg_offset_y * w,
            bg_scale: 1.0 + (full.bg_scale - 1.0) * w,
            bg_blur_boost: full.bg_blur_boost * w,
            lens_distortion: full.lens_distortion * w,
            lens_vignette: full.lens_vignette * w,
        }
    }
}

/// One frame of zoom dynamics derived from a [`ZoomEffect`]: the perspective tilt
/// plus every other channel (window shift/lift, shadow shift, background parallax
/// and optical lens distortion) an effect may move. All fields are additive with
/// identity defaults, so payloads written before a channel existed parse unchanged.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoomTilt {
    /// Rotation about the horizontal axis, radians.
    #[serde(default)]
    pub pitch: f64,
    /// Rotation about the vertical axis, radians.
    #[serde(default)]
    pub yaw: f64,
    /// Rotation about the view (Z) axis, radians; `+` rolls clockwise in y-down space.
    #[serde(default)]
    pub roll: f64,
    /// Perspective distance as a multiple of the layer's long side; `0.0` disables division.
    #[serde(default)]
    pub perspective: f64,
    /// Window shift toward/away from the focus, as a fraction of the canvas size.
    #[serde(default)]
    pub window_offset_x: f64,
    #[serde(default)]
    pub window_offset_y: f64,
    /// Depth lift in `0..=1`: how far the window floats above the background plane.
    #[serde(default)]
    pub window_lift: f64,
    /// Drop-shadow shift, as a fraction of the layer's short side (opposite the tilt).
    #[serde(default)]
    pub shadow_offset_x: f64,
    #[serde(default)]
    pub shadow_offset_y: f64,
    /// Shadow depth boost in `0..=1` derived from the lift (opacity/blur growth).
    #[serde(default)]
    pub shadow_lift: f64,
    /// Background counter-parallax offset in UV units (`±0.10` reads as a 10% pan).
    #[serde(default)]
    pub bg_offset_x: f64,
    #[serde(default)]
    pub bg_offset_y: f64,
    /// Background plane scale (`1.0` = identity; `1.08` magnifies the far plane).
    #[serde(default = "default_bg_scale")]
    pub bg_scale: f64,
    /// Depth-of-field blur boost in `0..=1` added to the background blur while zoomed.
    #[serde(default)]
    pub bg_blur_boost: f64,
    /// Optical barrel distortion coefficient (`0` = straight); only [`ZoomEffect::Lens`].
    #[serde(default)]
    pub lens_distortion: f64,
    /// Soft radial focus vignette strength in `0..=1`; only [`ZoomEffect::Lens`].
    #[serde(default)]
    pub lens_vignette: f64,
}

const fn default_bg_scale() -> f64 {
    1.0
}

impl Default for ZoomTilt {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ZoomTilt {
    /// No tilt, no shift, no parallax, no distortion: every point stays put.
    pub const IDENTITY: Self = Self {
        pitch: 0.0,
        yaw: 0.0,
        roll: 0.0,
        perspective: 0.0,
        window_offset_x: 0.0,
        window_offset_y: 0.0,
        window_lift: 0.0,
        shadow_offset_x: 0.0,
        shadow_offset_y: 0.0,
        shadow_lift: 0.0,
        bg_offset_x: 0.0,
        bg_offset_y: 0.0,
        bg_scale: 1.0,
        bg_blur_boost: 0.0,
        lens_distortion: 0.0,
        lens_vignette: 0.0,
    };

    /// `true` when this tilt leaves every point where it found it.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.pitch == 0.0
            && self.yaw == 0.0
            && self.roll == 0.0
            && self.perspective == 0.0
            && self.window_offset_x == 0.0
            && self.window_offset_y == 0.0
            && self.window_lift == 0.0
            && self.shadow_offset_x == 0.0
            && self.shadow_offset_y == 0.0
            && self.shadow_lift == 0.0
            && self.bg_offset_x == 0.0
            && self.bg_offset_y == 0.0
            && self.bg_scale == 1.0
            && self.bg_blur_boost == 0.0
            && self.lens_distortion == 0.0
            && self.lens_vignette == 0.0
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
///
/// `borderWidth`/`borderColor` and the shape-transition `keyframes` are kept
/// only so older project files deserialize cleanly: the renderer never draws a
/// camera border and always uses the static `shape` (see `ezdit-scene`).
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
    /// Legacy camera border width; ignored at render time (webcam layers never border).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_width: Option<f64>,
    /// Legacy camera border colour; ignored at render time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<String>,
    /// Legacy shape transitions; ignored at render time (the static shape always wins).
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
    /// Space from the canvas border in authored pixels (1080p reference) for
    /// edge-anchored positions; clamped to `0.0..=200.0` when resolved. `None`
    /// uses [`DEFAULT_CAPTION_MARGIN`]. Centre anchors ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<f64>,
}

/// Default caption space-from-border in authored pixels (1080p reference) used
/// when [`CaptionStyle::margin`] is `None`.
pub const DEFAULT_CAPTION_MARGIN: f64 = 48.0;

/// Largest caption/keystroke space-from-border accepted from the UI, in authored
/// pixels (1080p reference).
pub const MAX_EDGE_MARGIN: f64 = 200.0;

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
            margin: None,
        }
    }
}

impl CaptionStyle {
    /// The effective space-from-border in authored pixels: the authored
    /// `margin` clamped to `0.0..=200.0`, or [`DEFAULT_CAPTION_MARGIN`] when
    /// absent (or non-finite). Only edge anchors consume it; the centre stays
    /// centred.
    #[must_use]
    pub fn margin_value(&self) -> f64 {
        self.margin
            .filter(|value| value.is_finite())
            .map_or(DEFAULT_CAPTION_MARGIN, |value| {
                value.clamp(0.0, MAX_EDGE_MARGIN)
            })
    }
}

/// One curated caption look, shown in the Captions panel as a visual
/// mini-preview card and applied as a single undoable style edit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionPreset {
    /// Stable identifier (`clean-pill`, `saas-card`, …).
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
            margin: None,
        }
    }

    /// Whether `style` matches this preset on every field the preset defines
    /// (position and space-from-border are placement, not part of the look,
    /// and are ignored).
    #[must_use]
    pub fn matches(&self, style: &CaptionStyle) -> bool {
        let mut candidate = self.style(style.position);
        candidate.margin = style.margin;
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

/// The curated caption presets, in panel order. Designed for software demos
/// and SaaS product videos: crisp sans/mono type on restrained plates.
pub const CAPTION_PRESETS: &[CaptionPreset] = &[
    CaptionPreset {
        id: "clean-pill",
        name: "Clean Pill",
        font: CaptionFont::Sans,
        size: 44.0,
        text_color: "#ffffff",
        outline_color: None,
        outline_width: None,
        background_color: "#0d1117",
        background_opacity: 0.72,
        background_radius: 999.0,
        highlight_color: "#60a5fa",
        font_weight: 600,
    },
    CaptionPreset {
        id: "minimal-shadow",
        name: "Minimal",
        font: CaptionFont::Sans,
        size: 46.0,
        text_color: "#ffffff",
        outline_color: Some("#000000"),
        outline_width: Some(2.5),
        background_color: "#000000",
        background_opacity: 0.0,
        background_radius: 0.0,
        highlight_color: "#fde047",
        font_weight: 600,
    },
    CaptionPreset {
        id: "saas-card",
        name: "SaaS Card",
        font: CaptionFont::Sans,
        size: 44.0,
        text_color: "#ffffff",
        outline_color: None,
        outline_width: None,
        background_color: "#0f172a",
        background_opacity: 0.82,
        background_radius: 12.0,
        highlight_color: "#38bdf8",
        font_weight: 600,
    },
    CaptionPreset {
        id: "dev-terminal",
        name: "Dev Mono",
        font: CaptionFont::Mono,
        size: 38.0,
        text_color: "#e2e8f0",
        outline_color: None,
        outline_width: None,
        background_color: "#0b0e14",
        background_opacity: 0.85,
        background_radius: 8.0,
        highlight_color: "#34d399",
        font_weight: 500,
    },
    CaptionPreset {
        id: "editorial-light",
        name: "Light Card",
        font: CaptionFont::Sans,
        size: 42.0,
        text_color: "#0f172a",
        outline_color: None,
        outline_width: None,
        background_color: "#ffffff",
        background_opacity: 0.90,
        background_radius: 12.0,
        highlight_color: "#4f46e5",
        font_weight: 600,
    },
    CaptionPreset {
        id: "broadcast",
        name: "Lower Third",
        font: CaptionFont::Sans,
        size: 42.0,
        text_color: "#ffffff",
        outline_color: None,
        outline_width: None,
        background_color: "#09090b",
        background_opacity: 0.80,
        background_radius: 6.0,
        highlight_color: "#fbbf24",
        font_weight: 600,
    },
];

/// Looks up a caption preset by id.
#[must_use]
pub fn caption_preset(id: &str) -> Option<&'static CaptionPreset> {
    CAPTION_PRESETS.iter().find(|preset| preset.id == id)
}

/// Extra-map key holding the project-wide default [`CaptionStyle`]
/// (see [`Project::caption_style`]). Stored in the preserved-unknown-fields
/// map like [`ZOOM_EFFECT_KEY`], so projects written before it existed read
/// back with no default and round-trip unchanged apart from the new key.
pub const CAPTION_STYLE_KEY: &str = "captionStyle";

/// Legacy extra-map key the CLI used for the caption default before
/// [`CAPTION_STYLE_KEY`] existed; still read as a fallback.
pub const LEGACY_CAPTION_STYLE_KEY: &str = "cliCaptionStyle";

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
    /// Space from the canvas border in authored pixels (1080p reference) for
    /// edge-anchored positions; clamped to `0.0..=200.0` when resolved. `None`
    /// uses [`DEFAULT_KEYSTROKE_MARGIN`]. Centre anchors ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<f64>,
}

/// Default keystroke space-from-border in authored pixels (1080p reference)
/// used when [`KeystrokeOverlayStyle::margin`] is `None`.
pub const DEFAULT_KEYSTROKE_MARGIN: f64 = 32.0;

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
            margin: None,
        }
    }
}

impl KeystrokeOverlayStyle {
    /// The effective space-from-border in authored pixels: the authored
    /// `margin` clamped to `0.0..=200.0`, or [`DEFAULT_KEYSTROKE_MARGIN`]
    /// when absent (or non-finite). Only edge anchors consume it.
    #[must_use]
    pub fn margin_value(&self) -> f64 {
        self.margin
            .filter(|value| value.is_finite())
            .map_or(DEFAULT_KEYSTROKE_MARGIN, |value| {
                value.clamp(0.0, MAX_EDGE_MARGIN)
            })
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

/// Default ramp length (seconds) for a camera fullscreen transition on each side.
pub const DEFAULT_CAMERA_FOCUS_TRANSITION: f64 = 0.85;

/// Default segment length (seconds) for a newly added camera fullscreen segment.
pub const DEFAULT_CAMERA_FOCUS_DURATION: f64 = 4.0;

const fn default_camera_focus_transition() -> f64 {
    DEFAULT_CAMERA_FOCUS_TRANSITION
}

/// A camera fullscreen / spotlight segment on the Effects lane.
///
/// While the playhead is inside `[start, end)` the webcam layer expands from its
/// authored picture-in-picture rect into the screen layer's exact rect (margins
/// and corner radius included) and back, while the screen layers shrink and fade
/// behind it. `transitionIn`/`transitionOut` are the ramp
/// lengths in seconds; the scene clamps them proportionally when they overlap.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraFocusSegment {
    pub id: CameraFocusId,
    pub start: f64,
    pub end: f64,
    #[serde(default = "default_camera_focus_transition")]
    pub transition_in: f64,
    #[serde(default = "default_camera_focus_transition")]
    pub transition_out: f64,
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
    /// Camera fullscreen / spotlight segments on the Effects lane. Empty in
    /// projects written before the effect existed, and omitted from JSON then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub camera_focus: Vec<CameraFocusSegment>,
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
            camera_focus: Vec::new(),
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

    /// The project-wide default caption style new captions inherit, if one
    /// was ever picked globally (inspector general card, CLI `captions
    /// style`). Persisted in the extra map under [`CAPTION_STYLE_KEY`] (the
    /// legacy CLI key [`LEGACY_CAPTION_STYLE_KEY`] is still read), so
    /// projects written before it existed read back as `None` and
    /// round-trip unchanged apart from the new key when a global style is
    /// chosen. A caption's own `style: Some(..)` always wins over this
    /// default at render time; global edits overwrite both.
    #[must_use]
    pub fn caption_style(&self) -> Option<CaptionStyle> {
        self.extra
            .get(CAPTION_STYLE_KEY)
            .or_else(|| self.extra.get(LEGACY_CAPTION_STYLE_KEY))
            .and_then(|value| serde_json::from_value::<CaptionStyle>(value.clone()).ok())
    }

    /// Sets (or clears, with `None`) the project-wide default caption style.
    /// Clearing also drops the legacy CLI key so the default stays cleared.
    pub fn set_caption_style(&mut self, style: Option<CaptionStyle>) {
        self.extra.remove(LEGACY_CAPTION_STYLE_KEY);
        match style {
            Some(style) => {
                if let Ok(value) = serde_json::to_value(style) {
                    self.extra.insert(CAPTION_STYLE_KEY.to_owned(), value);
                }
            }
            None => {
                self.extra.remove(CAPTION_STYLE_KEY);
            }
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
        assert!(
            json.get("cameraFocus").is_none(),
            "empty camera focus is omitted"
        );
    }

    #[test]
    fn camera_focus_segments_round_trip_with_default_transitions() {
        // A pre-effect project has no `cameraFocus` key and reads back empty.
        let legacy: Project =
            serde_json::from_value(serde_json::json!({ "id": "p1", "name": "Old" }))
                .expect("old project parses");
        assert!(legacy.camera_focus.is_empty());

        // Missing transition fields default to 0.85s on each side.
        let segment: CameraFocusSegment = serde_json::from_value(serde_json::json!({
            "id": "cf1", "start": 2.0, "end": 5.0
        }))
        .expect("segment without transitions parses");
        assert_eq!(segment.transition_in, DEFAULT_CAMERA_FOCUS_TRANSITION);
        assert_eq!(segment.transition_out, DEFAULT_CAMERA_FOCUS_TRANSITION);

        let mut project = Project::blank(ProjectId::from("p"), "Untitled");
        project.camera_focus = vec![CameraFocusSegment {
            id: CameraFocusId::from("cf1"),
            start: 2.0,
            end: 5.0,
            transition_in: 0.45,
            transition_out: 0.6,
            extra: Extra::new(),
        }];
        let json = serde_json::to_value(&project).expect("serialises");
        assert_eq!(json["cameraFocus"][0]["transitionIn"], 0.45);
        assert_eq!(json["cameraFocus"][0]["transitionOut"], 0.6);
        let back: Project = serde_json::from_value(json).expect("round-trips");
        assert_eq!(back.camera_focus, project.camera_focus);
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
        assert!(caption_preset("clean-pill").is_some());
        assert!(caption_preset("saas-card").is_some());
        assert!(
            caption_preset("bold-viral").is_none(),
            "retired tacky preset"
        );
        assert!(caption_preset("clean").is_none(), "retired preset id");
        assert!(caption_preset("nope").is_none());
        let ids: Vec<&str> = CAPTION_PRESETS.iter().map(|preset| preset.id).collect();
        assert_eq!(
            ids,
            [
                "clean-pill",
                "minimal-shadow",
                "saas-card",
                "dev-terminal",
                "editorial-light",
                "broadcast"
            ],
            "the SaaS-demo preset set, in panel order"
        );
        // A pre-preset payload (no colour fields) still parses with theme defaults.
        let legacy: CaptionStyle =
            serde_json::from_value(serde_json::json!({ "font": "sans", "size": 48 }))
                .expect("legacy style parses");
        assert!(legacy.text_color.is_none());
        assert!(legacy.background_color.is_none());
        assert!(legacy.font_weight.is_none());
        assert!(
            legacy.margin.is_none(),
            "pre-margin payloads stay margin-less"
        );
    }

    #[test]
    fn edge_margin_is_additive_optional_and_clamped_on_resolve() {
        // Absent margin: omitted from JSON, resolves to the sensible default.
        let plain = CaptionStyle::default();
        assert_eq!(plain.margin, None);
        let json = serde_json::to_value(&plain).expect("serialises");
        assert!(
            json.get("margin").is_none(),
            "None margin stays omitted: {json}"
        );
        assert_eq!(plain.margin_value(), DEFAULT_CAPTION_MARGIN);
        assert_eq!(DEFAULT_CAPTION_MARGIN, 48.0);

        // Authored margin round-trips under the camelCase key.
        let spaced = CaptionStyle {
            margin: Some(120.0),
            ..CaptionStyle::default()
        };
        let json = serde_json::to_value(&spaced).expect("serialises");
        assert_eq!(json["margin"], 120.0);
        let back: CaptionStyle = serde_json::from_value(json).expect("parses");
        assert_eq!(back, spaced);
        assert_eq!(back.margin_value(), 120.0);

        // Out-of-range and non-finite authored values clamp/default on resolve
        // (the stored value itself is preserved for round-trip).
        for (authored, expected) in [(0.0, 0.0), (-5.0, 0.0), (999.0, MAX_EDGE_MARGIN)] {
            let style = CaptionStyle {
                margin: Some(authored),
                ..CaptionStyle::default()
            };
            assert_eq!(style.margin_value(), expected, "margin {authored}");
        }
        let wild = CaptionStyle {
            margin: Some(f64::NAN),
            ..CaptionStyle::default()
        };
        assert_eq!(wild.margin_value(), DEFAULT_CAPTION_MARGIN);

        // Keystrokes follow the same additive pattern with their own default.
        let keys = KeystrokeOverlayStyle::default();
        assert_eq!(keys.margin, None);
        assert_eq!(keys.margin_value(), DEFAULT_KEYSTROKE_MARGIN);
        assert_eq!(DEFAULT_KEYSTROKE_MARGIN, 32.0);
        let json = serde_json::to_value(&keys).expect("serialises");
        assert!(json.get("margin").is_none(), "None stays omitted: {json}");
        let spaced_keys: KeystrokeOverlayStyle =
            serde_json::from_value(serde_json::json!({ "enabled": true, "margin": 64 }))
                .expect("parses");
        assert_eq!(spaced_keys.margin, Some(64.0));
        assert_eq!(spaced_keys.margin_value(), 64.0);
    }

    #[test]
    fn project_caption_default_round_trips_through_extra() {
        let mut project = Project::blank(ProjectId::from("p"), "Untitled");
        assert_eq!(project.caption_style(), None, "no default until picked");
        let style = CaptionStyle {
            size: 44.0,
            margin: Some(80.0),
            ..CaptionStyle::default()
        };
        project.set_caption_style(Some(style.clone()));
        assert_eq!(project.caption_style(), Some(style.clone()));
        let json = serde_json::to_value(&project).expect("serialises");
        assert_eq!(json["captionStyle"]["margin"], 80.0);
        let back: Project = serde_json::from_value(json).expect("round-trips");
        assert_eq!(back.caption_style(), Some(style));
        let mut cleared = back;
        cleared.set_caption_style(None);
        assert_eq!(cleared.caption_style(), None);
        assert!(cleared.extra.get(CAPTION_STYLE_KEY).is_none());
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
            assert!(
                effect.tilt(-1.0, 0.25, 0.75, 3.0).is_identity(),
                "{effect:?} must be flat below weight 0"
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
        // Pre-channel payloads (pitch/yaw/perspective only) still parse, rest identity.
        let legacy: ZoomTilt = serde_json::from_value(
            serde_json::json!({ "pitch": 0.1, "yaw": -0.2, "perspective": 3.0 }),
        )
        .expect("legacy tilt parses");
        assert_eq!(legacy.roll, 0.0);
        assert_eq!(legacy.bg_scale, 1.0);
        assert_eq!(legacy.lens_distortion, 0.0);
        assert_eq!(ZoomTilt::default(), ZoomTilt::IDENTITY);
    }

    #[test]
    fn zoom_effects_are_genuinely_distinct() {
        let stage = ZoomEffect::Tilt3d.tilt(1.0, 0.5, 0.5, 0.0);
        let parallax = ZoomEffect::Dynamic3d.tilt(1.0, 1.0, 0.5, 0.0);
        let dolly = ZoomEffect::Dolly.tilt(1.0, 1.0, 0.5, 0.0);
        let float_a = ZoomEffect::Float.tilt(1.0, 0.5, 0.5, 0.0);
        let float_b = ZoomEffect::Float.tilt(1.0, 0.5, 0.5, 1.1);
        let lens = ZoomEffect::Lens.tilt(1.0, 0.5, 0.5, 0.0);

        // 3D Stage: strong orbit even at centre focus, strong perspective, lifted shadow.
        assert!(
            stage.pitch.abs() > 0.2,
            "stage pitch {} must read as 3D",
            stage.pitch
        );
        assert!((stage.perspective - 2.1).abs() < 1e-9);
        assert!(stage.shadow_lift > 0.5 && stage.window_lift > 0.5);
        assert!(stage.lens_distortion == 0.0 && stage.bg_blur_boost < 0.3);

        // Parallax Depth: window leans toward the focus, background counter-pans hard,
        // scales up and blurs — the channels no other effect combines at this depth.
        assert!(parallax.yaw.abs() > 0.3 && parallax.roll.abs() > 0.05);
        assert!(parallax.window_offset_x > 0.03);
        assert!(
            parallax.bg_offset_x < -0.06,
            "bg must counter-pan: {}",
            parallax.bg_offset_x
        );
        assert!((parallax.bg_scale - 1.08).abs() < 1e-9);
        assert!(parallax.bg_blur_boost > 0.5);
        assert!(parallax.window_offset_x * parallax.bg_offset_x < 0.0);

        // Dolly Crane: mostly pitch + roll + vertical drift, weak yaw, slow bg drift.
        assert!(dolly.pitch.abs() > 0.1 && dolly.yaw.abs() < 0.1);
        assert!(
            dolly.roll.abs() > 0.04,
            "dolly roll {} must show",
            dolly.roll
        );
        assert!(
            dolly.window_offset_y < -0.015,
            "crane drifts up: {}",
            dolly.window_offset_y
        );
        assert!(
            dolly.bg_offset_y > 0.0,
            "background trails downward: {}",
            dolly.bg_offset_y
        );
        assert!(dolly.perspective > stage.perspective);

        // Handheld Float: alive — the sway actually moves with time on every axis.
        assert!((float_a.pitch - float_b.pitch).abs() > 0.01);
        assert!((float_a.yaw - float_b.yaw).abs() > 0.01);
        assert!((float_a.roll - float_b.roll).abs() > 0.01);
        assert!((float_a.window_offset_x - float_b.window_offset_x).abs() > 0.002);
        assert!(float_a.bg_offset_x * float_a.window_offset_x <= 0.001);

        // Lens Focus: the only optical channel in the set.
        assert!(
            lens.lens_distortion > 0.15,
            "lens distortion {}",
            lens.lens_distortion
        );
        assert!(lens.lens_vignette > 0.4);
        for effect in ZoomEffect::ALL {
            if effect != ZoomEffect::Lens {
                let t = effect.tilt(1.0, 0.75, 0.25, 1.7);
                assert_eq!(t.lens_distortion, 0.0, "{effect:?} must not distort");
                assert_eq!(t.lens_vignette, 0.0, "{effect:?} must not vignette");
            }
        }
        // Every non-classic effect is visibly non-flat fully zoomed, from centre focus.
        for effect in ZoomEffect::ALL {
            if effect != ZoomEffect::Classic {
                assert!(!effect.tilt(1.0, 0.5, 0.5, 0.0).is_identity(), "{effect:?}");
                assert!(!effect.tilt(1.0, 1.0, 1.0, 4.0).is_identity(), "{effect:?}");
            }
        }
        // Lens shares the `lens` serde name and round-trips.
        assert_eq!(
            serde_json::to_value(ZoomEffect::Lens).expect("serialises"),
            serde_json::json!("lens")
        );
    }
}
