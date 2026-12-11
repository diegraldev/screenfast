#![forbid(unsafe_code)]

//! Pure telemetry fusion, screen mapping and the cursor-vision fallback.
//!
//! [`TelemetryTrack`] is defined in `ezdit-core` because capture, auto-edit and storage all need
//! it. This crate fuses relative input with absolute vision samples, maps normalized coordinates
//! back to physical screen pixels, and recovers the pointer from captured frames when the desktop
//! exposes no cursor metadata (Wayland). No I/O, no threads.

pub mod buffer;
pub mod cursor_vision;
pub mod fuse;
pub mod screen_map;

pub use buffer::{
    TelemetryBuffer, TelemetryBufferOptions, build_track, clamp01, cursor_shape, mouse_button,
    normalize_client_point,
};
pub use cursor_vision::{
    CURSOR_NAME_PRIORITY, CursorDetection, CursorDetector, CursorVisionOptions, Frame, GrayFrame,
    TemplateBank, XcursorImage, build_cursor_mask, classify_cursor_name, detect_cursor,
    parse_xcursor, to_gray,
};
pub use fuse::{
    AbsoluteSample, CompanionEvent, FusionOptions, FusionResult, FusionStats, VisionSample,
    absolute_point, fuse_track, reanchor_track,
};
pub use screen_map::{
    CENTER, CapturedSurface, CompanionDisplay, MonitorGeometry, NormalizedPoint, normalize_point,
    resolve_monitor,
};

use ezdit_core::{CursorShape, TelemetryEvent, TelemetryRect, TelemetrySource, TelemetryTrack};

/// A captured monitor or window in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenMap {
    /// Surface width in physical pixels.
    pub width: u32,
    /// Surface height in physical pixels.
    pub height: u32,
    /// Virtual-desktop origin X, when the surface is a monitor.
    pub origin_x: f64,
    /// Virtual-desktop origin Y, when the surface is a monitor.
    pub origin_y: f64,
}

impl ScreenMap {
    /// Creates a map for a captured surface.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            origin_x: 0.0,
            origin_y: 0.0,
        }
    }

    /// Converts a normalized point into physical screen pixels.
    #[must_use]
    pub fn to_screen(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.origin_x + x * f64::from(self.width),
            self.origin_y + y * f64::from(self.height),
        )
    }

    /// Converts physical screen pixels into a normalized point.
    #[must_use]
    pub fn to_normalized(&self, x: f64, y: f64) -> (f64, f64) {
        let width = f64::from(self.width);
        let height = f64::from(self.height);
        if width <= 0.0 || height <= 0.0 {
            return (0.0, 0.0);
        }
        ((x - self.origin_x) / width, (y - self.origin_y) / height)
    }
}

fn to_companion(event: &TelemetryEvent, width: u32, height: u32) -> Option<CompanionEvent> {
    let px = |x: f64| x * f64::from(width);
    let py = |y: f64| y * f64::from(height);
    Some(match event {
        TelemetryEvent::Move { t, x, y } => CompanionEvent::Move {
            t: *t,
            x: px(*x),
            y: py(*y),
        },
        TelemetryEvent::Down { t, x, y, button } => CompanionEvent::Down {
            t: *t,
            x: Some(px(*x)),
            y: Some(py(*y)),
            button: *button,
        },
        TelemetryEvent::Up { t, x, y, button } => CompanionEvent::Up {
            t: *t,
            x: Some(px(*x)),
            y: Some(py(*y)),
            button: *button,
        },
        TelemetryEvent::Wheel { t, x, y, dx, dy } => CompanionEvent::Wheel {
            t: *t,
            dx: *dx,
            dy: *dy,
            x: Some(px(*x)),
            y: Some(py(*y)),
        },
        TelemetryEvent::Key {
            t,
            key,
            code,
            modifiers,
            down,
        } => CompanionEvent::Key {
            t: *t,
            key: key.clone(),
            code: code.clone(),
            modifiers: *modifiers,
            down: *down,
        },
        TelemetryEvent::Cursor { .. } => return None,
    })
}

/// Fuses a relative tab track with an optional vision track.
///
/// The relative track contributes absolute normalized positions plus key and click events; the
/// vision track contributes absolute positions sampled from the captured frames. Vision wins where
/// it exists because it does not drift, and the relative events fill the gaps.
#[must_use]
pub fn fuse_relative(relative: &TelemetryTrack, vision: Option<&TelemetryTrack>) -> TelemetryTrack {
    let width = relative.width.max(1);
    let height = relative.height.max(1);
    let inputs: Vec<CompanionEvent> = relative
        .events
        .iter()
        .filter_map(|event| to_companion(event, width, height))
        .collect();
    let samples: Vec<VisionSample> = vision
        .into_iter()
        .flat_map(|track| track.events.iter())
        .filter_map(|event| match event {
            TelemetryEvent::Move { t, x, y } => Some(VisionSample {
                t: *t,
                x: *x,
                y: *y,
                confidence: 1.0,
                shape: None,
            }),
            _ => None,
        })
        .collect();
    let options = FusionOptions {
        width,
        height,
        ..Default::default()
    };
    let mut result = fuse_track(&inputs, &samples, options);

    let mut cursors: Vec<TelemetryEvent> = relative
        .events
        .iter()
        .chain(vision.into_iter().flat_map(|track| track.events.iter()))
        .filter(|event| matches!(event, TelemetryEvent::Cursor { .. }))
        .cloned()
        .collect();
    cursors.sort_by(|a, b| a.time().total_cmp(&b.time()));
    let mut last_shape: Option<CursorShape> = None;
    for cursor in cursors {
        if let TelemetryEvent::Cursor { shape, .. } = cursor {
            if last_shape == Some(shape) {
                continue;
            }
            last_shape = Some(shape);
        }
        result.events.push(cursor);
    }
    result.events.sort_by(|a, b| a.time().total_cmp(&b.time()));

    let mut track = TelemetryTrack::new(relative.source, width, height);
    track.events = result.events;
    track.hud_rects = relative.hud_rects.clone();
    track
}

/// Rewrites a track's events from its own captured surface into `map`'s surface.
///
/// Both surfaces live on the same desktop, with the track's surface origin at `(0, 0)`. The
/// physical pixels an event refers to are preserved, so a resolution or crop change moves
/// coordinates instead of dropping them. Points outside the target surface are clamped into it,
/// because they are not visible there either way.
#[must_use]
pub fn map_track(track: &TelemetryTrack, map: &ScreenMap) -> TelemetryTrack {
    let source_width = f64::from(track.width.max(1));
    let source_height = f64::from(track.height.max(1));
    let target_width = f64::from(map.width.max(1));
    let target_height = f64::from(map.height.max(1));
    let map_x = |x: f64| clamp01((x * source_width - map.origin_x) / target_width);
    let map_y = |y: f64| clamp01((y * source_height - map.origin_y) / target_height);

    let events = track
        .events
        .iter()
        .map(|event| match event {
            TelemetryEvent::Move { t, x, y } => TelemetryEvent::Move {
                t: *t,
                x: map_x(*x),
                y: map_y(*y),
            },
            TelemetryEvent::Down { t, x, y, button } => TelemetryEvent::Down {
                t: *t,
                x: map_x(*x),
                y: map_y(*y),
                button: *button,
            },
            TelemetryEvent::Up { t, x, y, button } => TelemetryEvent::Up {
                t: *t,
                x: map_x(*x),
                y: map_y(*y),
                button: *button,
            },
            TelemetryEvent::Wheel { t, x, y, dx, dy } => TelemetryEvent::Wheel {
                t: *t,
                x: map_x(*x),
                y: map_y(*y),
                dx: *dx,
                dy: *dy,
            },
            TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => event.clone(),
        })
        .collect();
    let hud_rects = track.hud_rects.as_ref().map(|rects| {
        rects
            .iter()
            .map(|rect| TelemetryRect {
                t: rect.t,
                x: map_x(rect.x),
                y: map_y(rect.y),
                w: clamp01(rect.w * source_width / target_width),
                h: clamp01(rect.h * source_height / target_height),
            })
            .collect()
    });

    let mut mapped = TelemetryTrack::new(track.source, map.width.max(1), map.height.max(1));
    mapped.events = events;
    mapped.hud_rects = hud_rects;
    mapped
}

/// Returns the absolute position of an event in physical pixels.
#[must_use]
pub fn event_to_screen(event: &TelemetryEvent, map: &ScreenMap) -> Option<(f64, f64)> {
    match event {
        TelemetryEvent::Move { x, y, .. }
        | TelemetryEvent::Down { x, y, .. }
        | TelemetryEvent::Up { x, y, .. }
        | TelemetryEvent::Wheel { x, y, .. } => Some(map.to_screen(*x, *y)),
        TelemetryEvent::Key { .. } | TelemetryEvent::Cursor { .. } => None,
    }
}

/// Builds an empty vision track for a screen map.
#[must_use]
pub fn empty_vision_track(map: &ScreenMap) -> TelemetryTrack {
    TelemetryTrack::new(TelemetrySource::Vision, map.width, map.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ezdit_core::{KeyModifiers, MouseButton};

    #[test]
    fn screen_map_round_trips() {
        let map = ScreenMap::new(1920, 1080);
        let (x, y) = map.to_screen(0.5, 0.25);
        assert_eq!((x, y), (960.0, 270.0));
        assert_eq!(map.to_normalized(x, y), (0.5, 0.25));
    }

    #[test]
    fn degenerate_screen_map_is_safe() {
        let map = ScreenMap::new(0, 0);
        assert_eq!(map.to_normalized(10.0, 10.0), (0.0, 0.0));
    }

    #[test]
    fn mapping_the_same_surface_is_a_no_op() {
        let mut track = TelemetryTrack::new(TelemetrySource::Tab, 1920, 1080);
        track.events = vec![TelemetryEvent::Move {
            t: 0.5,
            x: 0.25,
            y: 0.75,
        }];
        let mapped = map_track(&track, &ScreenMap::new(1920, 1080));
        assert_eq!(mapped.events, track.events);
    }

    #[test]
    fn mapping_to_a_sub_surface_preserves_physical_pixels() {
        let mut track = TelemetryTrack::new(TelemetrySource::Companion, 1920, 1080);
        track.events = vec![TelemetryEvent::Down {
            t: 0.0,
            x: 0.5,
            y: 0.5,
            button: MouseButton::Left,
        }];
        // The target surface is the top-left quarter of the captured desktop.
        let mapped = map_track(&track, &ScreenMap::new(960, 540));
        assert_eq!(mapped.width, 960);
        assert_eq!(
            mapped.events,
            vec![TelemetryEvent::Down {
                t: 0.0,
                x: 1.0,
                y: 1.0,
                button: MouseButton::Left,
            }]
        );
    }

    #[test]
    fn relative_track_with_vision_keeps_key_and_cursor_events() {
        let mut relative = TelemetryTrack::new(TelemetrySource::Tab, 1000, 500);
        relative.events = vec![
            TelemetryEvent::Move {
                t: 0.0,
                x: 0.2,
                y: 0.4,
            },
            TelemetryEvent::Cursor {
                t: 0.0,
                shape: CursorShape::Pointer,
            },
            TelemetryEvent::Key {
                t: 0.1,
                key: "a".to_owned(),
                code: "KeyA".to_owned(),
                modifiers: KeyModifiers::default(),
                down: true,
            },
        ];
        let fused = fuse_relative(&relative, None);
        assert!(
            fused
                .events
                .iter()
                .any(|event| matches!(event, TelemetryEvent::Key { key, .. } if key == "a"))
        );
        assert!(
            fused
                .events
                .iter()
                .any(|event| matches!(event, TelemetryEvent::Cursor { .. }))
        );
        assert_eq!((fused.width, fused.height), (1000, 500));
    }

    #[test]
    fn empty_vision_track_matches_the_map() {
        let track = empty_vision_track(&ScreenMap::new(1280, 720));
        assert_eq!(track.source, TelemetrySource::Vision);
        assert_eq!((track.width, track.height), (1280, 720));
        assert!(track.is_empty());
    }
}
