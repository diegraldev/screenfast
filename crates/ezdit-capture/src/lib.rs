//! Screen, webcam, mic and system audio capture plus the recording session.
//!
//! Platform backends implement [`CaptureBackend`]; the session state machine, telemetry recording
//! and file writing are shared. The session never blocks the UI thread: encoders write fragmented
//! MP4 files on worker threads.

#![deny(unsafe_code)]

use ezdit_core::TelemetryTrack;
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod devices;
mod errors;
pub mod phone_camera;
mod session;
mod state;
mod telemetry_recorder;
mod writer;

pub mod platform;

#[cfg(target_os = "linux")]
pub use platform::linux::{CursorMetadataMode, CursorSample, CursorTelemetry, LinuxCaptureBackend};

#[cfg(target_os = "macos")]
pub use platform::macos::{MacCaptureBackend, Permission};

// The pure Windows capture helpers are compiled on every platform so their unit tests run on the
// host; the FFI half lives in `platform_windows` below and only exists on Windows.
#[cfg(not(target_os = "windows"))]
#[cfg_attr(not(test), allow(dead_code))]
#[path = "platform/windows/protocol.rs"]
mod windows_protocol;

/// The Windows screen, system-audio and webcam capture backend.
#[cfg(target_os = "windows")]
#[path = "platform/windows/mod.rs"]
pub mod platform_windows;

#[cfg(target_os = "windows")]
pub use platform_windows::{WindowsCaptureBackend, exclude_window_from_capture};

pub use devices::{
    AudioCapture, AudioDeviceRequest, CpalMicCapture, DeviceCatalog, DeviceInfo, DeviceKind,
    DeviceOption, VideoDeviceRequest, camera_request, is_loopback_label, list_devices,
    microphone_request, preferred_system_audio, to_device_catalog,
};
pub use errors::{
    CaptureFailure, RecorderErrorCode, cancelled_error, describe_capture_failure,
    device_error_message, missing_screen_error, storage_error_message,
};
pub use phone_camera::{
    PHONE_CAMERA_DEFAULT_PORT, PHONE_CAMERA_DEVICE_ID, PHONE_CAMERA_LABEL, PhoneCameraServer,
    PhoneCameraStatus, decode_jpeg_frame, format_phone_url, is_phone_camera_id, lan_ipv4,
    query_token, validate_token,
};
pub use session::{
    EncoderFactory, RecordingSession, SessionConfig, VideoEncoder, default_hud_position,
    hud_rect_is_usable,
};
pub use state::{
    Clock, ManualClock, RecorderClock, SystemClock, TransitionError, assert_transition,
    begin_clock, can_transition, countdown_remaining, elapsed_seconds, format_elapsed,
    freeze_clock, pause_clock, resume_clock,
};
pub use telemetry_recorder::{
    HUD_COLLAPSED_HEIGHT, HUD_COLLAPSED_WIDTH, HUD_DOT_HEIGHT, HUD_DOT_WIDTH, HUD_HEIGHT,
    HUD_MAX_HEIGHT, HUD_MAX_WIDTH, HUD_MIN_WIDTH, HUD_WIDTH, HudRect, HudRectMapping, HudRectSpace,
    HudRectTracker, HudRectTrackerOptions, InputTelemetryProvider, TelemetryRecorder,
    cursor_shape_from_name, hud_position, is_compact_hud_size, is_plausible_hud_rect,
    is_tiled_hud_size, normalize_hud_rects, pip_rects_from_samples,
};
pub use writer::{
    ChunkBacklog, DEFAULT_HIGH_WATER_BYTES, EncodedSample, MAX_SAMPLE_DURATION_SECS,
    MIN_SAMPLE_DURATION_SECS, Mp4AssetWriter, VideoSpec, WavAssetWriter, WrittenAsset,
    sample_duration_from_gap,
};

/// What kind of surface the user picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureSurface {
    /// A monitor.
    Monitor,
    /// A window.
    Window,
    /// A browser tab (unused natively, kept for telemetry compatibility).
    Browser,
    /// Unknown.
    #[default]
    Unknown,
}

/// Explicit recorder lifecycle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecorderPhase {
    /// Nothing is recording.
    #[default]
    Idle,
    /// Opening the OS screen-share picker and waiting for the capture stream.
    Preparing,
    /// Counting down.
    Countdown,
    /// Recording.
    Recording,
    /// Recording is paused.
    Paused,
    /// Flushing files.
    Stopping,
    /// Finished successfully.
    Stopped,
    /// Discarded.
    Cancelled,
}

/// Where the floating control HUD lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PanelMode {
    /// Native picture-in-picture window.
    Pip,
    /// In-app overlay.
    Overlay,
    /// Hidden.
    #[default]
    None,
}

/// One independently editable recording source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssetKind {
    /// Screen recording.
    Screen,
    /// Webcam recording.
    Webcam,
    /// Microphone.
    Mic,
    /// System audio.
    SystemAudio,
}

/// A finished source file in the project bundle.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedAsset {
    pub id: String,
    pub kind: AssetKind,
    pub mime_type: String,
    pub file_name: String,
    pub bytes: u64,
    pub duration: f64,
    /// Seconds from the shared take start until this source delivered its first frame.
    ///
    /// Video files are muxed from content time zero, so a source that started late (webcam
    /// warm-up) carries a positive offset here and timeline placement shifts its clip by it,
    /// keeping lip-sync with the mic. Audio files pad the delay as leading silence and
    /// report zero.
    #[serde(default)]
    pub start_offset: f64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Whether the file itself carries an audio track. Audio sources always do; screen/webcam
    /// files gain one when finalisation muxes the paired WAV in (see the recorder's
    /// `mux_take_audio`), so import can mark the video asset `hasAudio` and drop the separate
    /// audio clip. Defaults to `false` for takes written before muxing existed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_audio: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Raw HUD position over time, in physical screen pixels.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipRectSample {
    pub t: f64,
    pub screen_x: f64,
    pub screen_y: f64,
    pub width: f64,
    pub height: f64,
    pub collapsed: bool,
}

/// Context handed to an external telemetry provider when a take starts.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct TelemetryProviderContext {
    pub surface: CaptureSurface,
    pub started_at: u64,
    /// Instant the take timeline starts (`t = 0` for events, video and audio alike).
    ///
    /// Providers that stamp events from an `Instant` (the platform input backend) must start
    /// at this origin instead of rebasing onto their first event, which used to shift the
    /// whole track by the delay between the take start and the first pointer event.
    pub origin: std::time::Instant,
    pub width: u32,
    pub height: u32,
}

/// A source of global input telemetry.
pub trait TelemetryProvider: Send {
    /// Starts collecting; the provider's `t = 0` must be this moment.
    fn start(&mut self, context: &TelemetryProviderContext) -> Result<(), CaptureError>;

    /// Pauses or resumes collection; events during a pause are dropped.
    fn set_active(&mut self, _active: bool) {}

    /// Reports the real captured-surface size once the first frame reveals it.
    ///
    /// Providers start before the first frame (with a nominal size); pointer positions
    /// normalized against the wrong surface are systematically offset, so providers that
    /// normalize coordinates should rescale what they collected so far.
    fn set_surface_size(&mut self, _width: u32, _height: u32) {}

    /// Stops collecting and returns the track, or `None` when nothing was captured.
    fn stop(&mut self) -> Result<Option<TelemetryTrack>, CaptureError>;
}

/// Recording options chosen in the recorder UI.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingOptions {
    pub webcam: bool,
    pub mic: bool,
    pub system_audio: bool,
    #[serde(default = "default_true")]
    pub telemetry: bool,
    pub prefer_surface: Option<CaptureSurface>,
    pub surface_id: Option<String>,
    pub frame_rate: Option<f64>,
    pub countdown_seconds: Option<f64>,
    pub cam_device_id: Option<String>,
    pub mic_device_id: Option<String>,
    pub system_audio_device_id: Option<String>,
    pub video_bits_per_second: Option<u64>,
    pub audio_bits_per_second: Option<u64>,
    pub floating_panel: Option<bool>,
    /// Whether the OS/compositor natively excludes the floating HUD from screen capture.
    ///
    /// `Some(false)` enables live HUD-rectangle masking on captured screen frames.
    #[serde(default)]
    pub hud_capture_excluded: Option<bool>,
    pub shortcuts: Option<bool>,
    pub file_name_prefix: Option<String>,
}

const fn default_true() -> bool {
    true
}

impl Default for RecordingOptions {
    fn default() -> Self {
        Self {
            webcam: false,
            mic: true,
            system_audio: true,
            telemetry: true,
            prefer_surface: None,
            surface_id: None,
            frame_rate: None,
            countdown_seconds: None,
            cam_device_id: None,
            mic_device_id: None,
            system_audio_device_id: None,
            video_bits_per_second: None,
            audio_bits_per_second: None,
            floating_panel: None,
            hud_capture_excluded: None,
            shortcuts: None,
            file_name_prefix: None,
        }
    }
}

/// A snapshot for the HUD and the recorder UI.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSnapshot {
    pub phase: RecorderPhase,
    pub elapsed: f64,
    pub countdown: u32,
    pub surface: CaptureSurface,
    pub panel_mode: PanelMode,
    pub mic_enabled: bool,
    pub cam_enabled: bool,
    pub has_mic: bool,
    pub has_webcam: bool,
    pub warnings: Vec<String>,
}

/// Everything a finished take produces.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingResult {
    pub id: String,
    pub started_at: u64,
    pub duration: f64,
    pub surface: CaptureSurface,
    pub panel_mode: PanelMode,
    pub screen: RecordedAsset,
    pub webcam: Option<RecordedAsset>,
    pub mic: Option<RecordedAsset>,
    pub system_audio: Option<RecordedAsset>,
    pub telemetry: TelemetryTrack,
    pub telemetry_file: Option<String>,
    pub pip_rects: Vec<PipRectSample>,
    pub warnings: Vec<String>,
}

/// A pickable surface.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureSurfaceInfo {
    pub id: String,
    pub name: String,
    pub kind: CaptureSurface,
    pub width: u32,
    pub height: u32,
}

/// A capture request handed to a platform backend.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct CaptureRequest {
    pub surface_id: Option<String>,
    pub include_webcam: bool,
    pub include_mic: bool,
    pub include_system_audio: bool,
    /// Loopback input the user explicitly picked, when the backend can honour it.
    pub system_audio_device_id: Option<String>,
    pub frame_rate: f64,
}

/// One captured video frame before encoding.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedFrame {
    /// Monotonic capture timestamp.
    pub timestamp: f64,
    /// Which recording source produced the frame.
    pub kind: AssetKind,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One block of captured audio before encoding, interleaved f32.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedAudio {
    /// Monotonic capture timestamp.
    pub timestamp: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

/// Receives captured video frames on a worker thread.
pub type FrameSink = Box<dyn FnMut(CapturedFrame) + Send>;

/// Receives captured audio blocks on a worker thread.
pub type AudioSink = Box<dyn FnMut(CapturedAudio) + Send>;

/// The platform seam for screen / webcam / audio capture.
pub trait CaptureBackend: Send {
    /// Lists surfaces the user may pick.
    fn surfaces(&self) -> Result<Vec<CaptureSurfaceInfo>, CaptureError>;

    /// Opens whatever the platform needs before the countdown: the system screen-share picker
    /// and a connected capture stream.
    ///
    /// Frames produced during this period are discarded by the backend; [`start`](Self::start)
    /// installs the real sink once the countdown ends. The default is a no-op, which is correct
    /// for platforms whose [`start`](Self::start) has no modal picker.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::Cancelled`] when the user dismisses the OS picker, and a
    /// user-readable error when the picker or stream cannot be opened.
    fn prepare(&mut self, _request: &CaptureRequest) -> Result<(), CaptureError> {
        Ok(())
    }

    /// Starts capturing video into the sink.
    fn start(&mut self, request: &CaptureRequest, sink: FrameSink) -> Result<(), CaptureError>;

    /// Starts system audio into `sink` when the backend supports it.
    ///
    /// Defaults to an actionable error so the session can warn and keep the video track.
    fn start_audio(&mut self, _sink: AudioSink) -> Result<(), CaptureError> {
        Err(CaptureError::Start {
            message:
                "this capture backend cannot record system audio; pick a loopback input instead."
                    .to_owned(),
        })
    }

    /// Stops capture and flushes the current file.
    fn stop(&mut self) -> Result<(), CaptureError>;
}

/// Capture errors, each with a user-readable fix.
#[derive(Debug, Error)]
pub enum CaptureError {
    /// A permission is missing.
    #[error("Permission needed: {message}")]
    Permission {
        /// The permission and the shortest path to grant it.
        message: String,
    },

    /// No surface matches the request.
    #[error("That screen or window is no longer available; pick another one.")]
    SurfaceGone,

    /// The encoder could not start.
    #[error("Could not start recording: {message}")]
    Start {
        /// Underlying reason.
        message: String,
    },

    /// Writing the take failed.
    #[error("Could not write the recording: {message}")]
    Write {
        /// Underlying reason.
        message: String,
    },

    /// The user cancelled the take.
    #[error("Recording was cancelled.")]
    Cancelled,

    /// The session was asked to do something its phase does not allow.
    #[error("Recording is in the wrong state: {message}")]
    State {
        /// What went wrong, in one sentence.
        message: String,
    },
}

/// The controller surface the HUD and shortcuts drive.
pub trait RecordingController {
    /// Returns the latest snapshot.
    fn snapshot(&self) -> RecordingSnapshot;

    /// Pauses recording.
    fn pause(&mut self);
    /// Resumes recording.
    fn resume(&mut self);
    /// Toggles pause and returns the new paused state.
    fn toggle_pause(&mut self) -> bool;
    /// Finalises the take.
    fn stop(&mut self) -> Result<Option<RecordingResult>, CaptureError>;
    /// Discards the take.
    fn cancel(&mut self) -> Result<(), CaptureError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_options_default_to_telemetry_on() {
        let options = RecordingOptions::default();
        assert!(options.telemetry);
        assert!(options.mic);
        assert!(options.system_audio);
        assert!(!options.webcam);
    }

    #[test]
    fn surfaces_serialise_as_camel_case() {
        let json = serde_json::to_value(CaptureSurface::Monitor).expect("serialises");
        assert_eq!(json, serde_json::json!("monitor"));
    }
}
