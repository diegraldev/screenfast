#![forbid(unsafe_code)]

//! Foundation crate: ids, timeline time, geometry, the playback transport, telemetry contracts
//! and the single user-facing error type.
//!
//! Everything here is pure and has no I/O, so every other crate may depend on it. The crate is
//! the base of the dependency direction documented in `docs/ARCHITECTURE.md`.

pub mod error;
pub mod geometry;
pub mod ids;
pub mod telemetry;
pub mod time;
pub mod transport;

pub use error::{Result, UserError};
pub use geometry::{Point, Rect, Size, Viewport};
pub use ids::{
    AssetId, BlurBlockId, CameraFocusId, CaptionId, ClipId, KeystrokeId, MediaAssetId, ProjectId,
    TrackId, ZoomId,
};
pub use telemetry::{
    CursorShape, KeyLabelOs, KeyModifiers, MouseButton, TelemetryEvent, TelemetryRect,
    TelemetrySource, TelemetryTrack,
};
pub use time::{
    DEFAULT_CANVAS_HEIGHT, DEFAULT_CANVAS_WIDTH, DEFAULT_FPS, MIN_DURATION, clamp_time,
    frame_to_time, sanitize_duration, time_to_frame,
};
pub use transport::{MIN_TRANSPORT_DURATION, Subscription, Transport};
